//! Explicit read-only credential reissue (`daily reissue --confirm`), offline
//! pre-promotion reissue step, and `reissue-pending-v1.json` reconciliation.
//!
//! Trusted local operator only. Never creates `F`, locks, or config files;
//! never opens SQLite directly from CLI; never prints secrets or raw paths.

use super::super::Outcome;
use super::resume::{self, Frame};
use super::*;
use mnemosyne_bridge::control::{BoundReissue, BoundReissueParams};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy,
    endpoint::{PublicationPin, read_endpoint_checked},
    fs_sec::daily::REISSUE_PENDING_LIMIT,
    lock::ResumeLock,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION,
    daily_reader::{DailyReaderStatus, DailyReissuePhase, MAX_READER_TTL_SECONDS, ReissueDbState},
    identity::CredentialId,
    overview::{
        OverviewBackend, OverviewFatalReason, encode_workspace_proof_input, is_lowercase_hex_64,
    },
};

const REISSUE_TOTAL_BUDGET: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReissueMode {
    Online,
    Offline,
    Upgrade,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReissuePending {
    pub version: u8,
    pub mode: ReissueMode,
    pub operation_id: Uuid,
    pub instance_id: Uuid,
    pub profile_key: String,
    pub profile_sha256: String,
    pub handoff_key: Option<String>,
    pub handoff_sha256: Option<String>,
    pub database_key: String,
    pub config_lock_key: String,
    pub old_delivery_sha256: String,
    pub old_credential_id: Uuid,
    pub old_slot_key: String,
    pub new_credential_id: Uuid,
    pub old_file_digests: Vec<String>,
    pub new_file_digests: Vec<String>,
    pub extra_args: Vec<String>,
    pub auth_version: i64,
    pub approved_ttl_seconds: u32,
}

impl ReissuePending {
    pub(super) fn parse(s: &Store) -> Result<Self, &'static str> {
        let (_, raw) = s.reissue_pending().ok_or("record_invalid")?;
        if raw.is_empty() || raw.len() > REISSUE_PENDING_LIMIT {
            return Err("record_invalid");
        }
        let text = std::str::from_utf8(raw).map_err(|_| "record_invalid")?;
        if !text.trim_ascii_start().starts_with('{') {
            return Err("record_invalid");
        }
        let p: Self = serde_json::from_slice(raw).map_err(|_| "record_invalid")?;
        let canonical = serde_json::to_vec(&p).map_err(|_| "record_invalid")?;
        if canonical != raw
            || p.version != 1
            || p.operation_id.is_nil()
            || p.instance_id.is_nil()
            || p.old_credential_id.is_nil()
            || p.new_credential_id.is_nil()
            || p.old_credential_id == p.new_credential_id
            || !(1..=9_007_199_254_740_991).contains(&p.auth_version)
            || !(1..=MAX_READER_TTL_SECONDS).contains(&p.approved_ttl_seconds)
            || !Pins::valid_key(&p.profile_key)
            || !Pins::valid_key(&p.database_key)
            || !Pins::valid_key(&p.config_lock_key)
            || !Pins::valid_key(&p.old_slot_key)
            || !is_lowercase_hex_64(&p.profile_sha256)
            || !is_lowercase_hex_64(&p.old_delivery_sha256)
            || p.old_file_digests.is_empty()
            || p.old_file_digests.len() != p.new_file_digests.len()
            || p.old_file_digests.len() > 2
            || !p.old_file_digests.iter().all(|d| is_lowercase_hex_64(d))
            || !p.new_file_digests.iter().all(|d| is_lowercase_hex_64(d))
            || p.extra_args.len() > 5
        {
            return Err("record_invalid");
        }
        match (p.mode, &p.handoff_key, &p.handoff_sha256) {
            (ReissueMode::Online, None, None) => {}
            (ReissueMode::Offline | ReissueMode::Upgrade, Some(hk), Some(hs))
                if Pins::valid_key(hk) && is_lowercase_hex_64(hs) => {}
            _ => return Err("record_invalid"),
        }
        let t = Profile::parse(s.bytes().ok_or("record_invalid")?).map_err(|_| "record_invalid")?;
        if t.target.backend != OverviewBackend::File
            || t.target.expected_instance != p.instance_id
            || s.profile_key() != Some(p.profile_key.as_str())
            || s.profile_sha256().as_deref() != Some(p.profile_sha256.as_str())
        {
            return Err("record_invalid");
        }
        Ok(p)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, &'static str> {
        let bytes = serde_json::to_vec(self).map_err(|_| "unavailable")?;
        if bytes.len() > REISSUE_PENDING_LIMIT {
            return Err("unavailable");
        }
        Ok(bytes)
    }
}

pub(super) struct ReissueReport {
    pub code: u8,
    pub result: &'static str,
    pub reason: &'static str,
    pub next: &'static str,
    pub db_revoked: Option<bool>,
    pub old_slot_cleaned: Option<bool>,
}

impl ReissueReport {
    fn invalid() -> Self {
        Self {
            code: 2,
            result: "invalid",
            reason: "invalid_input",
            next: "check_input",
            db_revoked: None,
            old_slot_cleaned: None,
        }
    }

    fn attention(reason: &'static str, next: &'static str) -> Self {
        Self {
            code: 3,
            result: "attention",
            reason,
            next,
            db_revoked: None,
            old_slot_cleaned: None,
        }
    }

    fn failed(reason: &'static str, next: &'static str) -> Self {
        Self {
            code: 1,
            result: "failed",
            reason,
            next,
            db_revoked: None,
            old_slot_cleaned: None,
        }
    }

    fn unknown(reason: &'static str, next: &'static str) -> Self {
        Self {
            code: 1,
            result: "unknown",
            reason,
            next,
            db_revoked: None,
            old_slot_cleaned: None,
        }
    }

    fn finish(self, json: bool) -> ExitCode {
        let line = if json {
            serde_json::json!({
                "version": 1,
                "action": "reissue",
                "result": self.result,
                "reason": self.reason,
                "db_revoked": self.db_revoked,
                "old_slot_cleaned": self.old_slot_cleaned,
                "next": self.next,
            })
            .to_string()
        } else {
            let hint = match (self.code, self.reason) {
                (0, _) => {
                    "新读证已签发、旧证已撤销且受管配置已更新，请在原工作区重载 MCP 或新开会话。"
                }
                (2, _) => "参数或确认开关无效，请检查命令并移除环境令牌。",
                (_, "pending") => {
                    "存在未决操作，请先执行 daily status 或 daily reconcile --confirm。"
                }
                (_, "outcome_unknown") => {
                    "换证结果未确认，请先执行 daily status 或 daily reconcile --confirm，禁止重发。"
                }
                _ => "换证未完成，请保留现场并按提示核对。",
            };
            format!(
                "{} reason={} next={} {hint}",
                self.result, self.reason, self.next
            )
        };
        if line.len() >= 4096 || writeln!(io::stdout().lock(), "{line}").is_err() {
            return ExitCode::FAILURE;
        }
        ExitCode::from(self.code)
    }
}

pub(in crate::daily) fn dispatch(args: &[&[u8]], json: bool, entry: Instant) -> ExitCode {
    let valid = matches!(
        args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(args),
        [b"daily", b"reissue", b"--confirm"]
    ) && env::var_os(ENV_AUTH_TOKEN_VAR).is_none();
    if !valid {
        return ReissueReport::invalid().finish(json);
    }
    let deadline = entry + REISSUE_TOTAL_BUDGET;
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return ReissueReport::failed("unavailable", "inspect").finish(json);
    };
    let report = rt.block_on(async {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let signal = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            flag.store(true, Ordering::Release);
        });
        tokio::select! {
            biased;
            _ = signal => ReissueReport::unknown("outcome_unknown", "reconcile"),
            _ = tokio::time::sleep_until(deadline) => ReissueReport::unknown("outcome_unknown", "reconcile"),
            res = execute_online_reissue(deadline, &cancel) => res,
        }
    });
    rt.shutdown_background();
    report.finish(json)
}

async fn execute_online_reissue(deadline: Instant, cancel: &AtomicBool) -> ReissueReport {
    let allowed = || !cancel.load(Ordering::Acquire) && Instant::now() < deadline;
    let mut store = match Store::open() {
        Ok(s) => s,
        Err(_) => return ReissueReport::failed("profile_invalid", "inspect"),
    };
    if store.load_daily_state().is_err() {
        return ReissueReport::failed("record_invalid", "inspect");
    }
    if store.has_conflicting_state() {
        return ReissueReport::failed("record_invalid", "inspect");
    }
    if store.pending().is_some() || store.reissue_pending().is_some() {
        return ReissueReport::attention("pending", "reconcile");
    }
    if store.handoff_bytes().is_some() || store.upgrade_handoff_bytes().is_some() {
        return ReissueReport::attention("parked", "resume_reissue");
    }
    let Some(profile_bytes) = store.bytes() else {
        return ReissueReport::failed("profile_missing", "inspect");
    };
    let Ok(profile) = Profile::parse(profile_bytes) else {
        return ReissueReport::failed("profile_invalid", "inspect");
    };
    if profile.target.backend != OverviewBackend::File {
        return ReissueReport::attention("unsupported_backend", "inspect");
    }
    let (Some(profile_key), Some(profile_sha256)) = (
        store.profile_key().map(str::to_owned),
        store.profile_sha256(),
    ) else {
        return ReissueReport::failed("profile_invalid", "inspect");
    };
    if store.identities()
        != Some((
            profile.pins.app_base.as_str(),
            profile.pins.profile_dir.as_str(),
        ))
    {
        return ReissueReport::attention("binding_changed", "inspect");
    }

    let expected_pins = [
        profile.pins.data.as_str(),
        profile.pins.runtime_base.as_str(),
        profile.pins.runtime_dir.as_str(),
        profile.pins.daemon_lock.as_str(),
        profile.pins.workspace.as_str(),
    ];
    let mut ctrl =
        match OverviewControl::open_binding_before(&profile.target, Some(expected_pins), deadline)
            .await
        {
            Ok(c) => c,
            Err(OverviewFatalReason::TargetChanged) => {
                return ReissueReport::attention("binding_changed", "inspect");
            }
            Err(OverviewFatalReason::Unsupported) => {
                return ReissueReport::attention("unsupported", "inspect");
            }
            Err(_) => return ReissueReport::failed("unavailable", "status"),
        };
    if ctrl.control_protocol_version() != CONTROL_PROTOCOL_VERSION {
        return ReissueReport::attention("unsupported", "inspect");
    }
    let Ok(ep) = read_endpoint_checked(ctrl.paths()) else {
        return ReissueReport::failed("unavailable", "status");
    };
    let Some(pin) = PublicationPin::capture(ctrl.paths(), &ep) else {
        return ReissueReport::failed("unavailable", "status");
    };
    if ctrl.bind_publication(pin).is_err() {
        return ReissueReport::attention("binding_changed", "inspect");
    }

    let paths = ctrl.paths().clone();
    let workspace_root = ctrl.workspace_root().to_path_buf();
    let workspace_key = ctrl.workspace_object_key().to_owned();
    let Some(runtime_base) = paths.runtime_dir.parent().map(Path::to_path_buf) else {
        return ReissueReport::failed("unavailable", "inspect");
    };
    let targets = [
        (paths.data_dir.as_path(), profile.pins.data.as_str()),
        (runtime_base.as_path(), profile.pins.runtime_base.as_str()),
        (workspace_root.as_path(), workspace_key.as_str()),
    ];
    if store.separated(targets).is_err() {
        return ReissueReport::failed("profile_invalid", "inspect");
    }

    let Ok(database_key) = inspect_existing_database_key(&paths.data_dir, &paths.db_file) else {
        return ReissueReport::failed("unavailable", "inspect");
    };
    let role_file = expected_role_file_name(profile.target.principal_id);
    if audit_data_dir(&paths.data_dir, &role_file, true).is_err()
        || audit_runtime_dir_running(&paths, profile.target.expected_instance).is_err()
    {
        return ReissueReport::attention("config_changed", "inspect");
    }

    // Exclusively lock workspace-config.lock before inspecting delivery or issuing Prepare.
    let Ok((cfg_lock, config_lock_key)) = open_existing_config_lock_with_key(&paths.data_dir)
    else {
        return ReissueReport::attention("config_changed", "inspect");
    };
    if cfg_lock.try_lock().is_err() {
        return ReissueReport::attention("busy", "inspect");
    }
    let Some(initial_delivery) = verify_held_delivery_strict(
        &cfg_lock,
        &config_lock_key,
        &paths.data_dir,
        &workspace_root,
        &workspace_key,
        &profile,
    ) else {
        return ReissueReport::attention("config_changed", "inspect");
    };
    if verify_readonly_installed_git_before(
        &workspace_root,
        &workspace_key,
        profile.client,
        deadline,
    )
    .await
    .is_err()
    {
        return ReissueReport::attention("config_changed", "inspect");
    }
    let Some(details) = crate::workspace_config::installed_reader_details(
        &workspace_root,
        &paths.data_dir,
        &runtime_base,
        profile.client,
    ) else {
        return ReissueReport::attention("config_changed", "inspect");
    };
    let old_slot_path = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{}.token", details.selector));
    let Ok(old_slot_key) = inspect_private_single_link_key(&old_slot_path) else {
        return ReissueReport::attention("credential_missing", "inspect");
    };
    let Some(delivery_binding) = crate::workspace_config::compute_reader_delivery_binding(
        profile.target.project_id,
        profile.target.workspace_id,
        profile.target.principal_id,
        &workspace_key,
    ) else {
        return ReissueReport::failed("unavailable", "inspect");
    };

    let bound_reissue = match BoundReissue::from_overview(&ctrl) {
        Ok(b) => b,
        Err(OverviewFatalReason::Unsupported) => {
            return ReissueReport::attention("unsupported", "inspect");
        }
        Err(_) => return ReissueReport::failed("unavailable", "inspect"),
    };

    // Step 1: Prepare on Daemon (no DB row or new slot written yet!).
    let operation_id = Uuid::new_v4();
    let prep_req_id = Uuid::new_v4();
    let Some(prep_proof_in) = encode_workspace_proof_input(
        prep_req_id,
        profile.target.project_id,
        profile.target.workspace_id,
        ctrl.workspace_canonical_path(),
        &workspace_key,
    ) else {
        return ReissueReport::failed("unavailable", "inspect");
    };
    let prep_proof = sha256_lower_hex(&prep_proof_in);
    let prepared = match bound_reissue
        .call(
            BoundReissueParams {
                phase: DailyReissuePhase::Prepare,
                request_id: prep_req_id,
                operation_id,
                project_id: profile.target.project_id,
                workspace_id: profile.target.workspace_id,
                principal_id: profile.target.principal_id,
                old_credential_id: details.selector,
                new_credential_id: None,
                workspace_proof: prep_proof,
                delivery_binding: delivery_binding.clone(),
                requested_ttl_seconds: None,
                confirm: true,
            },
            deadline,
        )
        .await
    {
        Ok(resp) if resp.state == ReissueDbState::Prepared => resp,
        Ok(_) => return ReissueReport::failed("invalid_response", "status"),
        Err(OverviewFatalReason::Conflict) => {
            return ReissueReport::attention("reissue_ineligible", "status");
        }
        Err(OverviewFatalReason::Unsupported) => {
            return ReissueReport::attention("unsupported", "inspect");
        }
        Err(_) => return ReissueReport::failed("unavailable", "status"),
    };

    let (Some(auth_version), Some(approved_ttl_seconds)) =
        (prepared.auth_version, prepared.approved_ttl_seconds)
    else {
        return ReissueReport::failed("invalid_response", "status");
    };
    let new_selector = prepared.new_credential_id;

    // Render expected new managed files and compute exact old/new SHA-256 digests.
    let Some(new_files) = crate::workspace_config::render_reader_files_for_selector(
        &paths.data_dir,
        &runtime_base,
        profile.client,
        new_selector,
        &details.extra_args,
    ) else {
        return ReissueReport::failed("unavailable", "inspect");
    };
    let old_file_digests: Vec<String> = details
        .files
        .iter()
        .map(|s| sha256_lower_hex(s.as_bytes()))
        .collect();
    let new_file_digests: Vec<String> = new_files
        .iter()
        .map(|s| sha256_lower_hex(s.as_bytes()))
        .collect();

    let old_delivery_sha256 = initial_delivery.delivery_sha256;
    // Step 2: Durably publish `reissue-pending-v1.json` BEFORE Daemon writes any slot or DB row!
    let pending = ReissuePending {
        version: 1,
        mode: ReissueMode::Online,
        operation_id,
        instance_id: profile.target.expected_instance,
        profile_key,
        profile_sha256,
        handoff_key: None,
        handoff_sha256: None,
        database_key,
        config_lock_key: config_lock_key.clone(),
        old_delivery_sha256: old_delivery_sha256.clone(),
        old_credential_id: details.selector,
        old_slot_key: old_slot_key.clone(),
        new_credential_id: new_selector,
        old_file_digests: old_file_digests.clone(),
        new_file_digests,
        extra_args: details.extra_args,
        auth_version,
        approved_ttl_seconds,
    };
    let Ok(pending_bytes) = pending.encode() else {
        return ReissueReport::failed("unavailable", "inspect");
    };
    if store
        .commit_reissue_pending(pending_bytes, || {
            ctrl.verify_unchanged().is_ok()
                && verify_held_config_lock(&cfg_lock, &paths.data_dir, &config_lock_key)
                && allowed()
        })
        .is_err()
    {
        return ReissueReport::unknown("intent_unknown", "reconcile");
    }

    // Step 3: Commit on Daemon (v12 incomplete -> write & verify new slot -> single atomic DB commit tx).
    let commit_req_id = Uuid::new_v4();
    let Some(commit_proof_in) = encode_workspace_proof_input(
        commit_req_id,
        profile.target.project_id,
        profile.target.workspace_id,
        ctrl.workspace_canonical_path(),
        &workspace_key,
    ) else {
        return ReissueReport::unknown("outcome_unknown", "reconcile");
    };
    let commit_proof = sha256_lower_hex(&commit_proof_in);
    let committed = match bound_reissue
        .call(
            BoundReissueParams {
                phase: DailyReissuePhase::Commit,
                request_id: commit_req_id,
                operation_id,
                project_id: profile.target.project_id,
                workspace_id: profile.target.workspace_id,
                principal_id: profile.target.principal_id,
                old_credential_id: details.selector,
                new_credential_id: Some(new_selector),
                workspace_proof: commit_proof,
                delivery_binding,
                requested_ttl_seconds: Some(approved_ttl_seconds),
                confirm: true,
            },
            deadline,
        )
        .await
    {
        Ok(resp) if resp.state == ReissueDbState::Committed => resp,
        _ => return ReissueReport::unknown("outcome_unknown", "reconcile"),
    };
    let _ = committed;

    // Step 4: Verify the new reader slot AND old slot object identity STRICTLY BEFORE mutating
    // managed workspace config files or deleting anything!
    let Ok(new_slot_key) = verify_new_reader_slot(&paths, new_selector) else {
        return ReissueReport {
            code: 1,
            result: "unknown",
            reason: "new_slot_missing",
            next: "inspect",
            db_revoked: Some(true),
            old_slot_cleaned: Some(false),
        };
    };
    let Ok(needs_old_cleanup) =
        verify_old_slot_ready_for_cleanup(&paths, details.selector, &old_slot_key)
    else {
        return ReissueReport {
            code: 3,
            result: "attention",
            reason: "old_slot_changed",
            next: "inspect",
            db_revoked: Some(true),
            old_slot_cleaned: Some(false),
        };
    };

    // Step 5: Conditionally replace managed config files & workspace-config-v1.json (strict old->new).
    if crate::workspace_config::install::replace_installed_reader_with_held_lock(
        HeldLockRef {
            file: &cfg_lock,
            key: &config_lock_key,
        },
        &paths.data_dir,
        &runtime_base,
        &workspace_root,
        &workspace_key,
        profile.target.project_id,
        profile.target.workspace_id,
        profile.target.principal_id,
        profile.client,
        new_selector,
        &old_delivery_sha256,
        &old_file_digests,
        &new_files,
        false,
    )
    .is_err()
    {
        return ReissueReport::unknown("delivery_unknown", "reconcile");
    }

    // Step 6: Precisely clean old slot; NEVER swallow cleanup failure or clear pending if it fails!
    if needs_old_cleanup
        && CredentialManager::cleanup_revoked_agent_file_slot(
            &paths,
            CredentialId(details.selector),
            Some(&old_slot_key),
        )
        .is_err()
    {
        return ReissueReport {
            code: 1,
            result: "unknown",
            reason: "old_slot_cleanup_failed",
            next: "inspect",
            db_revoked: Some(true),
            old_slot_cleaned: Some(false),
        };
    }

    // Step 7: Verify new ordinary credential health + unique project_list on the pinned publication.
    let new_slot_path = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{new_selector}.token"));
    let new_slot_ok = || {
        inspect_private_single_link_key(&new_slot_path)
            .ok()
            .as_deref()
            == Some(new_slot_key.as_str())
            && allowed()
    };
    if ctrl
        .confirm_active_reader_project(
            new_selector,
            profile.target.project_id,
            deadline,
            new_slot_ok,
        )
        .await
        .is_err()
    {
        return ReissueReport::unknown("verification_unknown", "reconcile");
    }

    // Step 8: Clear `reissue-pending-v1.json`.
    if store
        .clear_reissue_pending(|| {
            ctrl.verify_unchanged().is_ok()
                && verify_held_config_lock(&cfg_lock, &paths.data_dir, &config_lock_key)
                && allowed()
        })
        .is_err()
    {
        return ReissueReport::unknown("cleanup_unknown", "reconcile");
    }

    ReissueReport {
        code: 0,
        result: "reissued",
        reason: "verified",
        next: "reload_client",
        db_revoked: Some(true),
        old_slot_cleaned: Some(true),
    }
}

/// Read-only `daily status` handler when `reissue-pending-v1.json` exists.
pub(in crate::daily) async fn pending_status(s: &Store, deadline: Instant) -> Outcome {
    if s.has_conflicting_state() {
        return Outcome::error(1, "unknown", "reissue_record_invalid");
    }
    let Ok(p) = ReissuePending::parse(s) else {
        return Outcome::error(1, "unknown", "reissue_record_invalid");
    };
    if p.mode == ReissueMode::Online {
        let Ok(profile) = Profile::parse(s.bytes().unwrap_or(&[])) else {
            return Outcome::error(1, "unknown", "reissue_record_invalid");
        };
        let pins = [
            profile.pins.data.as_str(),
            &profile.pins.runtime_base,
            &profile.pins.runtime_dir,
            &profile.pins.daemon_lock,
            &profile.pins.workspace,
        ];
        if let Ok(ctrl) =
            OverviewControl::open_binding_before(&profile.target, Some(pins), deadline).await
            && let Ok(bound) = BoundReissue::from_overview(&ctrl)
            && let Some(binding) = crate::workspace_config::compute_reader_delivery_binding(
                profile.target.project_id,
                profile.target.workspace_id,
                profile.target.principal_id,
                ctrl.workspace_object_key(),
            )
            && let req_id = Uuid::new_v4()
            && let Some(proof_in) = encode_workspace_proof_input(
                req_id,
                profile.target.project_id,
                profile.target.workspace_id,
                ctrl.workspace_canonical_path(),
                ctrl.workspace_object_key(),
            )
            && bound
                .call(
                    BoundReissueParams {
                        phase: DailyReissuePhase::Status,
                        request_id: req_id,
                        operation_id: p.operation_id,
                        project_id: profile.target.project_id,
                        workspace_id: profile.target.workspace_id,
                        principal_id: profile.target.principal_id,
                        old_credential_id: p.old_credential_id,
                        new_credential_id: Some(p.new_credential_id),
                        workspace_proof: sha256_lower_hex(&proof_in),
                        delivery_binding: binding,
                        requested_ttl_seconds: None,
                        confirm: false,
                    },
                    deadline,
                )
                .await
                .is_ok()
        {
            return Outcome::error(3, "existing", "reissue_pending");
        }
    }
    Outcome::error(3, "existing", "reissue_pending")
}

/// Verifies the replacement reader credential file slot exists, is a private single-link file,
/// parses cleanly, matches `new_credential_id` by cryptographic selector, and did not drift
/// across the read (TOCTOU guard). MUST run BEFORE mutating workspace config, deleting the old
/// slot, or updating a parked handoff — even when the new credential has already expired!
pub(super) fn verify_new_reader_slot(
    paths: &ResolvedPaths,
    new_credential_id: Uuid,
) -> Result<String, &'static str> {
    let slot_path = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{new_credential_id}.token"));
    let key_before = inspect_private_single_link_key(&slot_path).map_err(|_| "new_slot_missing")?;
    let id = CredentialId(new_credential_id);
    let _token = CredentialManager::for_agent(paths, CredentialPolicy::ProtectedFileOnly, id)
        .load_agent(id)
        .map_err(|_| "new_slot_missing")?;
    if inspect_private_single_link_key(&slot_path).ok().as_deref() != Some(key_before.as_str()) {
        return Err("new_slot_missing");
    }
    Ok(key_before)
}

/// Verifies the predecessor reader credential slot BEFORE mutating workspace config or removing
/// anything. Returns `Ok(false)` if already removed, `Ok(true)` if the exact pinned original
/// object is still present and safe to remove, or `Err("old_slot_changed")` if an unrecognized
/// or replaced object occupies the path (never deleting it!).
pub(super) fn verify_old_slot_ready_for_cleanup(
    paths: &ResolvedPaths,
    old_credential_id: Uuid,
    expected_old_slot_key: &str,
) -> Result<bool, &'static str> {
    let slot_path = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{old_credential_id}.token"));
    if is_not_found(&slot_path) {
        return Ok(false);
    }
    let actual_key = inspect_private_single_link_key(&slot_path).map_err(|_| "old_slot_changed")?;
    if actual_key != expected_old_slot_key {
        return Err("old_slot_changed");
    }
    let id = CredentialId(old_credential_id);
    let _token = CredentialManager::for_agent(paths, CredentialPolicy::ProtectedFileOnly, id)
        .load_agent(id)
        .map_err(|_| "old_slot_changed")?;
    if inspect_private_single_link_key(&slot_path).ok().as_deref() != Some(expected_old_slot_key) {
        return Err("old_slot_changed");
    }
    Ok(true)
}

/// Offline pre-promotion reissue step executed BEFORE native `resume` during
/// `daily resume --reissue --confirm` or `daily resume --upgrade --reissue --confirm`.
///
/// Strictly verifies full original stopped evidence (pins, DB object key, clean shutdown
/// receipt key+SHA, zero endpoint/sidecars, delivery digest, schema v14) BEFORE spawning
/// the Daemon maintenance child or writing any intent/slot/DB row.
pub(super) async fn run_offline_reissue_step(
    upgrade_mode: bool,
    end: Instant,
    cancel: &AtomicBool,
) -> Result<(), &'static str> {
    let allowed = || !cancel.load(Ordering::Acquire) && Instant::now() < end;
    let mut store = Store::open().map_err(|_| "unavailable")?;
    store.load_daily_state().map_err(|_| "binding_changed")?;
    if store.has_conflicting_state()
        || store.pending().is_some()
        || store.reissue_pending().is_some()
    {
        return Err("pending");
    }
    let is_upgrade_handoff = store.upgrade_handoff_bytes().is_some();
    if is_upgrade_handoff && !upgrade_mode {
        return Err("upgrade_required");
    }
    let handoff_raw = if is_upgrade_handoff {
        store.upgrade_handoff_bytes().ok_or("not_parked")?
    } else {
        store.handoff_bytes().ok_or("not_parked")?
    };
    let handoff_key = if is_upgrade_handoff {
        store.upgrade_handoff_key().ok_or("not_parked")?.to_owned()
    } else {
        store.handoff_key().ok_or("not_parked")?.to_owned()
    };
    let handoff_sha256 = sha256_lower_hex(handoff_raw);

    // Full strict Site preflight BEFORE spawning child or mutating anything!
    let site = resume::Site::open(&store)?;
    if site.t.target.backend != OverviewBackend::File {
        return Err("unsupported_backend");
    }
    site.c.try_lock().map_err(|_| "busy")?;
    site.git(end).await?;
    // Acquire daemon.lock briefly to confirm exclusive offline ownership AND verify full
    // original stopped evidence (DB key, shutdown receipt key+SHA, zero endpoint/sidecars,
    // delivery_sha256, schema v14, auth.token, agent slot) BEFORE spawning maintenance child!
    let preflight_daemon_lock = ResumeLock::acquire(
        &site.paths.lock_file,
        &site.t.pins.daemon_lock,
        site.t.target.expected_instance,
    )
    .map_err(|e| {
        if e == ExistingLockError::Busy {
            "busy"
        } else {
            "binding_changed"
        }
    })?;
    let (handoff, selector, old_auth_key, old_slot_key) =
        site.stopped_with_options(&store, upgrade_mode, false)?;
    let (Some(profile_key), Some(profile_sha256)) = (
        store.profile_key().map(str::to_owned),
        store.profile_sha256(),
    ) else {
        return Err("binding_changed");
    };
    if profile_key != handoff.profile_key || profile_sha256 != handoff.profile_sha256 {
        return Err("binding_changed");
    }
    let details = crate::workspace_config::installed_reader_details(
        &site.w,
        &site.paths.data_dir,
        &site.r,
        site.t.client,
    )
    .ok_or("delivery_changed")?;
    if details.selector != selector {
        return Err("delivery_changed");
    }
    if !preflight_daemon_lock.verify() || !allowed() {
        return Err("unavailable");
    }
    // Release daemon.lock right before spawning the child (parent keeps exclusive workspace-config.lock).
    drop(preflight_daemon_lock);

    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| "unavailable")?;
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| "unavailable")?;
    let (input, Frame::Hello { b, challenge }) = resume::recv_frame(input, end).await? else {
        return Err("unavailable");
    };
    let operation_id = Uuid::new_v4();
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    if millis == 0 || !allowed() {
        return Err("unavailable");
    }
    resume::send_frame(
        &mut output,
        &Frame::ReissuePrepare {
            b,
            challenge,
            operation_id,
            allow_previous_control: upgrade_mode,
            millis,
        },
        end,
    )?;
    let (
        input,
        Frame::ReissuePrepared {
            b: resp_b,
            operation_id: resp_op,
            new_credential_id,
            auth_version,
            approved_ttl_seconds,
        },
    ) = resume::recv_frame(input, end).await?
    else {
        return Err("reissue_ineligible");
    };
    if resp_b != b || resp_op != operation_id || new_credential_id == details.selector {
        return Err("unavailable");
    }

    let new_files = crate::workspace_config::render_reader_files_for_selector(
        &site.paths.data_dir,
        &site.r,
        site.t.client,
        new_credential_id,
        &details.extra_args,
    )
    .ok_or("unavailable")?;
    let old_file_digests: Vec<String> = details
        .files
        .iter()
        .map(|s| sha256_lower_hex(s.as_bytes()))
        .collect();
    let new_file_digests: Vec<String> = new_files
        .iter()
        .map(|s| sha256_lower_hex(s.as_bytes()))
        .collect();

    // Publish `reissue-pending-v1.json` BEFORE sending ReissueCommit to child!
    let pending = ReissuePending {
        version: 1,
        mode: if upgrade_mode {
            ReissueMode::Upgrade
        } else {
            ReissueMode::Offline
        },
        operation_id,
        instance_id: site.t.target.expected_instance,
        profile_key,
        profile_sha256,
        handoff_key: Some(handoff_key),
        handoff_sha256: Some(handoff_sha256),
        database_key: handoff.database_key.clone(),
        config_lock_key: site.ck.clone(),
        old_delivery_sha256: handoff.delivery_sha256.clone(),
        old_credential_id: details.selector,
        old_slot_key: old_slot_key.clone(),
        new_credential_id,
        old_file_digests: old_file_digests.clone(),
        new_file_digests,
        extra_args: details.extra_args,
        auth_version,
        approved_ttl_seconds,
    };
    let pending_bytes = pending.encode()?;
    store
        .commit_reissue_pending(pending_bytes, || {
            verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck) && allowed()
        })
        .map_err(|_| "intent_unknown")?;
    let (pending_key, pending_raw) = store.reissue_pending().ok_or("intent_unknown")?;
    let pending_key = pending_key.to_owned();
    let pending_sha256 = sha256_lower_hex(pending_raw);

    // Tell Daemon child to verify published intent + original stopped evidence, then commit!
    resume::send_frame(
        &mut output,
        &Frame::ReissueCommit {
            b,
            operation_id,
            new_credential_id,
            pending_key,
            pending_sha256,
        },
        end,
    )?;
    let (_, frame) = resume::recv_frame(input, end)
        .await
        .map_err(|_| "outcome_unknown")?;
    let Frame::ReissueCommitted {
        b: c_b,
        operation_id: c_op,
        new_credential_id: c_new,
        ..
    } = frame
    else {
        return Err("outcome_unknown");
    };
    if c_b != b || c_op != operation_id || c_new != new_credential_id {
        return Err("outcome_unknown");
    }
    drop(output);
    let wait_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().is_ok_and(|s| s.is_some()) {
            break;
        }
        if Instant::now() >= wait_deadline || Instant::now() >= end {
            return Err("outcome_unknown");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Re-acquire daemon.lock and confirm zero sidecars, intact DB/auth/shutdown receipt!
    let daemon_lock = ResumeLock::acquire(
        &site.paths.lock_file,
        &site.t.pins.daemon_lock,
        site.t.target.expected_instance,
    )
    .map_err(|_| "outcome_unknown")?;
    if audit_data_dir(
        &site.paths.data_dir,
        &expected_role_file_name(site.t.target.principal_id),
        false,
    )
    .is_err()
        || inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
            .ok()
            .as_deref()
            != Some(handoff.database_key.as_str())
        || inspect_private_single_link_key(&site.paths.secret_file)
            .ok()
            .as_deref()
            != Some(old_auth_key.as_str())
        || audit_runtime_dir_stopped(&site.paths, None).is_err()
        || !matches!(
            inspect_shutdown_receipt(&site.paths, site.t.target.expected_instance),
            ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                if key == &handoff.shutdown_key && sha256 == &handoff.shutdown_sha256
        )
    {
        return Err("outcome_unknown");
    }

    // Verify NEW slot AND OLD slot identity STRICTLY BEFORE mutating workspace config or handoff!
    let _new_slot_key = verify_new_reader_slot(&site.paths, new_credential_id)?;
    let needs_old_cleanup =
        verify_old_slot_ready_for_cleanup(&site.paths, details.selector, &old_slot_key)?;

    // Conditionally replace managed config files & workspace-config-v1.json (strict old->new).
    let updated_snap = crate::workspace_config::install::replace_installed_reader_with_held_lock(
        HeldLockRef {
            file: &site.c,
            key: &site.ck,
        },
        &site.paths.data_dir,
        &site.r,
        &site.w,
        &site.t.pins.workspace,
        site.t.target.project_id,
        site.t.target.workspace_id,
        site.t.target.principal_id,
        site.t.client,
        new_credential_id,
        &handoff.delivery_sha256,
        &old_file_digests,
        &new_files,
        false,
    )
    .map_err(|_| "delivery_unknown")?;

    // Clean old slot — NEVER swallow cleanup failure or clear pending if cleanup fails!
    if needs_old_cleanup {
        CredentialManager::cleanup_revoked_agent_file_slot(
            &site.paths,
            CredentialId(details.selector),
            Some(&old_slot_key),
        )
        .map_err(|_| "old_slot_cleanup_failed")?;
    }

    // Conditionally update handoff delivery_sha256 (preserving original shutdown evidence!).
    let updated_handoff = Handoff {
        delivery_sha256: updated_snap.delivery_sha256,
        ..handoff
    };
    let updated_handoff_bytes = updated_handoff
        .to_strict_bytes()
        .map_err(|_| "outcome_unknown")?;
    store
        .replace_handoff_bytes(is_upgrade_handoff, updated_handoff_bytes, || {
            daemon_lock.verify()
                && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                && allowed()
        })
        .map_err(|_| "outcome_unknown")?;

    // Clear `reissue-pending-v1.json`.
    store
        .clear_reissue_pending(|| {
            daemon_lock.verify()
                && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                && allowed()
        })
        .map_err(|_| "cleanup_unknown")?;

    drop(daemon_lock);
    drop(site);
    Ok(())
}

/// Reconciles an existing `reissue-pending-v1.json` (both online and offline modes).
/// Never starts a daemon, never issues a new credential, never activates, never guesses from PID.
pub(super) async fn reconcile_reissue(
    end: Instant,
    cancel: &AtomicBool,
) -> Result<&'static str, &'static str> {
    let allowed = || Instant::now() < end && !cancel.load(Ordering::Acquire);
    let mut store = Store::open().map_err(|_| "record_invalid")?;
    store.load_daily_state().map_err(|_| "record_invalid")?;
    if store.has_conflicting_state() || store.pending().is_some() {
        return Err("record_invalid");
    }
    let p = ReissuePending::parse(&store)?;
    // Strictly verify profile, pins, separated dirs, private dirs, and config lock BEFORE any mutation!
    let site = resume::Site::open(&store)?;
    if site.t.target.backend != OverviewBackend::File {
        return Err("unsupported_backend");
    }
    if p.instance_id != site.t.target.expected_instance
        || store.profile_key() != Some(&p.profile_key)
        || store.profile_sha256() != Some(p.profile_sha256.clone())
    {
        return Err("binding_changed");
    }
    site.c.try_lock().map_err(|_| "busy")?;
    if site.ck != p.config_lock_key {
        return Err("delivery_changed");
    }
    // Strictly verify real on-disk database object key matches `p.database_key` BEFORE any action!
    let actual_db_key = inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
        .map_err(|_| "binding_changed")?;
    if actual_db_key != p.database_key {
        return Err("binding_changed");
    }
    site.git(end).await?;

    let new_files = crate::workspace_config::render_reader_files_for_selector(
        &site.paths.data_dir,
        &site.r,
        site.t.client,
        p.new_credential_id,
        &p.extra_args,
    )
    .ok_or("delivery_changed")?;
    let computed_new_digests: Vec<String> = new_files
        .iter()
        .map(|s| sha256_lower_hex(s.as_bytes()))
        .collect();
    if computed_new_digests != p.new_file_digests {
        return Err("delivery_changed");
    }

    if p.mode == ReissueMode::Online {
        let pins = [
            site.t.pins.data.as_str(),
            &site.t.pins.runtime_base,
            &site.t.pins.runtime_dir,
            &site.t.pins.daemon_lock,
            &site.t.pins.workspace,
        ];
        let mut ctrl = OverviewControl::open_binding_before(&site.t.target, Some(pins), end)
            .await
            .map_err(|_| "outcome_unknown")?;
        let ep = read_endpoint_checked(ctrl.paths()).map_err(|_| "outcome_unknown")?;
        let pin = PublicationPin::capture(ctrl.paths(), &ep).ok_or("outcome_unknown")?;
        ctrl.bind_publication(pin).map_err(|_| "binding_changed")?;
        let bound = BoundReissue::from_overview(&ctrl).map_err(|_| "outcome_unknown")?;
        let delivery_binding = site.delivery_binding()?;
        let req_id = Uuid::new_v4();
        let proof_in = encode_workspace_proof_input(
            req_id,
            site.t.target.project_id,
            site.t.target.workspace_id,
            ctrl.workspace_canonical_path(),
            &site.t.pins.workspace,
        )
        .ok_or("outcome_unknown")?;
        let status = bound
            .call(
                BoundReissueParams {
                    phase: DailyReissuePhase::Status,
                    request_id: req_id,
                    operation_id: p.operation_id,
                    project_id: site.t.target.project_id,
                    workspace_id: site.t.target.workspace_id,
                    principal_id: site.t.target.principal_id,
                    old_credential_id: p.old_credential_id,
                    new_credential_id: Some(p.new_credential_id),
                    workspace_proof: sha256_lower_hex(&proof_in),
                    delivery_binding: delivery_binding.clone(),
                    requested_ttl_seconds: None,
                    confirm: false,
                },
                end,
            )
            .await
            .map_err(|_| "outcome_unknown")?;

        match status.state {
            ReissueDbState::Committed => {
                if status.new_status == Some(DailyReaderStatus::Blocked)
                    || status.old_revoked != Some(true)
                    || status.auth_version != Some(p.auth_version)
                    || status.approved_ttl_seconds != Some(p.approved_ttl_seconds)
                {
                    return Err("reader_not_ready");
                }
                // Re-verify publication & DB object key, and verify BOTH new slot AND old slot
                // STRICTLY BEFORE mutating workspace config or removing anything (even if expired!).
                ctrl.verify_unchanged().map_err(|_| "binding_changed")?;
                if inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
                    .ok()
                    .as_deref()
                    != Some(p.database_key.as_str())
                {
                    return Err("binding_changed");
                }
                let new_slot_key = verify_new_reader_slot(&site.paths, p.new_credential_id)?;
                let needs_old_cleanup = verify_old_slot_ready_for_cleanup(
                    &site.paths,
                    p.old_credential_id,
                    &p.old_slot_key,
                )?;

                crate::workspace_config::install::replace_installed_reader_with_held_lock(
                    HeldLockRef {
                        file: &site.c,
                        key: &site.ck,
                    },
                    &site.paths.data_dir,
                    &site.r,
                    &site.w,
                    &site.t.pins.workspace,
                    site.t.target.project_id,
                    site.t.target.workspace_id,
                    site.t.target.principal_id,
                    site.t.client,
                    p.new_credential_id,
                    &p.old_delivery_sha256,
                    &p.old_file_digests,
                    &new_files,
                    true,
                )
                .map_err(|_| "delivery_changed")?;

                // NEVER swallow old slot cleanup failure or clear pending if cleanup fails!
                if needs_old_cleanup {
                    CredentialManager::cleanup_revoked_agent_file_slot(
                        &site.paths,
                        CredentialId(p.old_credential_id),
                        Some(&p.old_slot_key),
                    )
                    .map_err(|_| "old_slot_cleanup_failed")?;
                }
                if status.new_status == Some(DailyReaderStatus::Expired) {
                    store
                        .clear_reissue_pending(|| {
                            ctrl.verify_unchanged().is_ok()
                                && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                                && allowed()
                        })
                        .map_err(|_| "outcome_unknown")?;
                    return Err("reader_expired");
                }
                let new_slot_path = site
                    .paths
                    .data_dir
                    .join("agent-credentials")
                    .join(format!("{}.token", p.new_credential_id));
                ctrl.confirm_active_reader_project(
                    p.new_credential_id,
                    site.t.target.project_id,
                    end,
                    || {
                        inspect_private_single_link_key(&new_slot_path)
                            .ok()
                            .as_deref()
                            == Some(new_slot_key.as_str())
                            && allowed()
                    },
                )
                .await
                .map_err(|_| "outcome_unknown")?;
                store
                    .clear_reissue_pending(|| {
                        ctrl.verify_unchanged().is_ok()
                            && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                            && allowed()
                    })
                    .map_err(|_| "outcome_unknown")?;
                Ok("reissue_completed")
            }
            // ALWAYS fence in-memory Prepared / NotStarted / Uncommitted* via confirmed
            // CleanupUncommitted under Daemon's management lock so no late Commit can succeed!
            ReissueDbState::Prepared
            | ReissueDbState::NotStarted
            | ReissueDbState::UncommittedIncomplete
            | ReissueDbState::UncommittedCleanupPending
            | ReissueDbState::UncommittedCleaned => {
                let clean_req_id = Uuid::new_v4();
                let clean_proof_in = encode_workspace_proof_input(
                    clean_req_id,
                    site.t.target.project_id,
                    site.t.target.workspace_id,
                    ctrl.workspace_canonical_path(),
                    &site.t.pins.workspace,
                )
                .ok_or("outcome_unknown")?;
                let cleaned = bound
                    .call(
                        BoundReissueParams {
                            phase: DailyReissuePhase::CleanupUncommitted,
                            request_id: clean_req_id,
                            operation_id: p.operation_id,
                            project_id: site.t.target.project_id,
                            workspace_id: site.t.target.workspace_id,
                            principal_id: site.t.target.principal_id,
                            old_credential_id: p.old_credential_id,
                            new_credential_id: Some(p.new_credential_id),
                            workspace_proof: sha256_lower_hex(&clean_proof_in),
                            delivery_binding,
                            requested_ttl_seconds: None,
                            confirm: true,
                        },
                        end,
                    )
                    .await
                    .map_err(|_| "outcome_unknown")?;
                if cleaned.state != ReissueDbState::UncommittedCleaned
                    && cleaned.state != ReissueDbState::NotStarted
                {
                    return Err("outcome_unknown");
                }
                let new_slot = site
                    .paths
                    .data_dir
                    .join("agent-credentials")
                    .join(format!("{}.token", p.new_credential_id));
                if !is_not_found(&new_slot) {
                    return Err("outcome_unknown");
                }
                verify_old_state_intact(
                    &site.c,
                    &site.ck,
                    &site.paths.data_dir,
                    &site.r,
                    &site.w,
                    &site.t.pins.workspace,
                    &site.t,
                    &p,
                )?;
                store
                    .clear_reissue_pending(|| {
                        ctrl.verify_unchanged().is_ok()
                            && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                            && allowed()
                    })
                    .map_err(|_| "outcome_unknown")?;
                Ok("reissue_aborted_clean")
            }
            ReissueDbState::Conflict => Err("record_invalid"),
        }
    } else {
        // Offline or Upgrade reissue reconciliation via Daemon maintenance child!
        let allow_prev = p.mode == ReissueMode::Upgrade;
        let is_upgrade_handoff = store.upgrade_handoff_bytes().is_some();
        if is_upgrade_handoff && !allow_prev {
            return Err("record_invalid");
        }
        let (handoff_key, handoff_raw) = if is_upgrade_handoff {
            (
                store
                    .upgrade_handoff_key()
                    .ok_or("record_invalid")?
                    .to_owned(),
                store.upgrade_handoff_bytes().ok_or("record_invalid")?,
            )
        } else {
            (
                store.handoff_key().ok_or("record_invalid")?.to_owned(),
                store.handoff_bytes().ok_or("record_invalid")?,
            )
        };
        let handoff_sha256 = sha256_lower_hex(handoff_raw);
        let handoff = Handoff::parse(handoff_raw).map_err(|_| "record_invalid")?;
        if handoff.profile_key != p.profile_key
            || handoff.profile_sha256 != p.profile_sha256
            || handoff.database_key != p.database_key
            || handoff.config_lock_key != p.config_lock_key
            || !is_not_found(&site.paths.endpoint_file)
            || site.db_schema_version()? != 14
        {
            return Err("binding_changed");
        }
        if audit_data_dir(
            &site.paths.data_dir,
            &expected_role_file_name(site.t.target.principal_id),
            false,
        )
        .is_err()
            || audit_runtime_dir_stopped(&site.paths, None).is_err()
            || !matches!(
                inspect_shutdown_receipt(&site.paths, site.t.target.expected_instance),
                ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                    if key == &handoff.shutdown_key && sha256 == &handoff.shutdown_sha256
            )
        {
            return Err("binding_changed");
        }
        let handoff_is_orig = p.handoff_key.as_deref() == Some(handoff_key.as_str())
            && p.handoff_sha256.as_deref() == Some(handoff_sha256.as_str())
            && handoff.delivery_sha256 == p.old_delivery_sha256;

        let exe = env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|_| "outcome_unknown")?;

        // Query offline DB status via Daemon child (which independently verifies all stopped evidence!).
        let (state, auth_version, approved_ttl_seconds, new_status, old_revoked) =
            run_offline_reconcile_child(&exe, false, end).await?;
        match state {
            ReissueDbState::Committed => {
                if new_status == Some(DailyReaderStatus::Blocked)
                    || old_revoked != Some(true)
                    || auth_version != Some(p.auth_version)
                    || approved_ttl_seconds != Some(p.approved_ttl_seconds)
                {
                    return Err("reader_not_ready");
                }
                let daemon_lock = ResumeLock::acquire(
                    &site.paths.lock_file,
                    &site.t.pins.daemon_lock,
                    site.t.target.expected_instance,
                )
                .map_err(|_| "outcome_unknown")?;
                if audit_data_dir(
                    &site.paths.data_dir,
                    &expected_role_file_name(site.t.target.principal_id),
                    false,
                )
                .is_err()
                    || inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
                        .ok()
                        .as_deref()
                        != Some(p.database_key.as_str())
                    || !matches!(
                        inspect_shutdown_receipt(&site.paths, site.t.target.expected_instance),
                        ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                            if key == &handoff.shutdown_key && sha256 == &handoff.shutdown_sha256
                    )
                {
                    return Err("binding_changed");
                }
                // Verify NEW slot AND OLD slot STRICTLY BEFORE mutating config, old slot, or handoff
                // (even when new_status == Expired!).
                let _new_slot_key = verify_new_reader_slot(&site.paths, p.new_credential_id)?;
                let needs_old_cleanup = verify_old_slot_ready_for_cleanup(
                    &site.paths,
                    p.old_credential_id,
                    &p.old_slot_key,
                )?;

                let updated_snap =
                    crate::workspace_config::install::replace_installed_reader_with_held_lock(
                        HeldLockRef {
                            file: &site.c,
                            key: &site.ck,
                        },
                        &site.paths.data_dir,
                        &site.r,
                        &site.w,
                        &site.t.pins.workspace,
                        site.t.target.project_id,
                        site.t.target.workspace_id,
                        site.t.target.principal_id,
                        site.t.client,
                        p.new_credential_id,
                        &p.old_delivery_sha256,
                        &p.old_file_digests,
                        &new_files,
                        true,
                    )
                    .map_err(|_| "delivery_changed")?;
                // Handoff MUST be either the exact original pre-reissue handoff or already updated
                // to the exact new delivery digest!
                if !handoff_is_orig && handoff.delivery_sha256 != updated_snap.delivery_sha256 {
                    return Err("binding_changed");
                }
                // NEVER swallow old slot cleanup failure!
                if needs_old_cleanup {
                    CredentialManager::cleanup_revoked_agent_file_slot(
                        &site.paths,
                        CredentialId(p.old_credential_id),
                        Some(&p.old_slot_key),
                    )
                    .map_err(|_| "old_slot_cleanup_failed")?;
                }
                if handoff.delivery_sha256 != updated_snap.delivery_sha256 {
                    let updated_handoff = Handoff {
                        delivery_sha256: updated_snap.delivery_sha256,
                        ..handoff
                    };
                    let bytes = updated_handoff
                        .to_strict_bytes()
                        .map_err(|_| "outcome_unknown")?;
                    store
                        .replace_handoff_bytes(is_upgrade_handoff, bytes, || {
                            daemon_lock.verify()
                                && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                                && allowed()
                        })
                        .map_err(|_| "outcome_unknown")?;
                }
                store
                    .clear_reissue_pending(|| {
                        daemon_lock.verify()
                            && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                            && allowed()
                    })
                    .map_err(|_| "outcome_unknown")?;
                if new_status == Some(DailyReaderStatus::Expired) {
                    return Err("reader_expired");
                }
                Ok("reissue_parked_completed")
            }
            ReissueDbState::UncommittedIncomplete | ReissueDbState::UncommittedCleanupPending => {
                if !handoff_is_orig {
                    return Err("binding_changed");
                }
                let (cleaned_state, _, _, _, _) =
                    run_offline_reconcile_child(&exe, true, end).await?;
                if cleaned_state != ReissueDbState::UncommittedCleaned
                    && cleaned_state != ReissueDbState::NotStarted
                {
                    return Err("outcome_unknown");
                }
                let new_slot = site
                    .paths
                    .data_dir
                    .join("agent-credentials")
                    .join(format!("{}.token", p.new_credential_id));
                if !is_not_found(&new_slot) {
                    return Err("outcome_unknown");
                }
                let daemon_lock = ResumeLock::acquire(
                    &site.paths.lock_file,
                    &site.t.pins.daemon_lock,
                    site.t.target.expected_instance,
                )
                .map_err(|_| "outcome_unknown")?;
                verify_old_state_intact(
                    &site.c,
                    &site.ck,
                    &site.paths.data_dir,
                    &site.r,
                    &site.w,
                    &site.t.pins.workspace,
                    &site.t,
                    &p,
                )?;
                store
                    .clear_reissue_pending(|| {
                        daemon_lock.verify()
                            && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                            && allowed()
                    })
                    .map_err(|_| "outcome_unknown")?;
                Ok("reissue_parked_aborted")
            }
            ReissueDbState::NotStarted | ReissueDbState::UncommittedCleaned => {
                if !handoff_is_orig {
                    return Err("binding_changed");
                }
                let new_slot = site
                    .paths
                    .data_dir
                    .join("agent-credentials")
                    .join(format!("{}.token", p.new_credential_id));
                if !is_not_found(&new_slot) {
                    return Err("outcome_unknown");
                }
                let daemon_lock = ResumeLock::acquire(
                    &site.paths.lock_file,
                    &site.t.pins.daemon_lock,
                    site.t.target.expected_instance,
                )
                .map_err(|_| "outcome_unknown")?;
                verify_old_state_intact(
                    &site.c,
                    &site.ck,
                    &site.paths.data_dir,
                    &site.r,
                    &site.w,
                    &site.t.pins.workspace,
                    &site.t,
                    &p,
                )?;
                store
                    .clear_reissue_pending(|| {
                        daemon_lock.verify()
                            && verify_held_config_lock(&site.c, &site.paths.data_dir, &site.ck)
                            && allowed()
                    })
                    .map_err(|_| "outcome_unknown")?;
                Ok("reissue_parked_aborted")
            }
            ReissueDbState::Conflict | ReissueDbState::Prepared => Err("record_invalid"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_old_state_intact(
    cfg_lock: &fs::File,
    config_lock_key: &str,
    data_dir: &Path,
    runtime_base: &Path,
    ws_root: &Path,
    ws_key: &str,
    profile: &Profile,
    p: &ReissuePending,
) -> Result<(), &'static str> {
    let snap = verify_held_delivery_strict(
        cfg_lock,
        config_lock_key,
        data_dir,
        ws_root,
        ws_key,
        profile,
    )
    .ok_or("delivery_changed")?;
    if snap.delivery_sha256 != p.old_delivery_sha256 {
        return Err("delivery_changed");
    }
    if crate::workspace_config::installed_reader(ws_root, data_dir, runtime_base, profile.client)
        != Some(p.old_credential_id)
    {
        return Err("delivery_changed");
    }
    let old_slot = data_dir
        .join("agent-credentials")
        .join(format!("{}.token", p.old_credential_id));
    if inspect_private_single_link_key(&old_slot).ok().as_deref() != Some(p.old_slot_key.as_str()) {
        return Err("delivery_changed");
    }
    Ok(())
}

type OfflineReconcileStatus = (
    ReissueDbState,
    Option<i64>,
    Option<u32>,
    Option<DailyReaderStatus>,
    Option<bool>,
);

async fn run_offline_reconcile_child(
    exe: &Path,
    cleanup_uncommitted: bool,
    end: Instant,
) -> Result<OfflineReconcileStatus, &'static str> {
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(exe).map_err(|_| "outcome_unknown")?;
    let (input, Frame::Hello { b, challenge }) = resume::recv_frame(input, end).await? else {
        return Err("outcome_unknown");
    };
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    if millis == 0 {
        return Err("outcome_unknown");
    }
    resume::send_frame(
        &mut output,
        &Frame::ReconcileReissue {
            b,
            challenge,
            cleanup_uncommitted,
            millis,
        },
        end,
    )?;
    let (
        _,
        Frame::ReissueStatus {
            b: resp_b,
            state,
            auth_version,
            approved_ttl_seconds,
            new_status,
            old_revoked,
        },
    ) = resume::recv_frame(input, end).await?
    else {
        return Err("outcome_unknown");
    };
    if resp_b != b {
        return Err("outcome_unknown");
    }
    drop(output);
    let wait_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().is_ok_and(|s| s.is_some()) {
            break;
        }
        if Instant::now() >= wait_deadline || Instant::now() >= end {
            return Err("outcome_unknown");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok((
        state,
        auth_version,
        approved_ttl_seconds,
        new_status,
        old_revoked,
    ))
}
