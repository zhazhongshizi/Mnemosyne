//! Trusted local operator only. Stored identifiers never confer authority.
mod park;
pub(crate) use park::resume::shared::managed_target;

use crate::overview::{self, StdinFailure};
use mnemosyne_bridge::control::OverviewControl;
use mnemosyne_platform::fs_sec::daily::{Failure, Store};
use mnemosyne_protocol::overview::*;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    env,
    io::{self, IsTerminal, Write},
    process::ExitCode,
    time::Duration,
};
use tokio::time::Instant;

type Client = OverviewClientKind;
type Fatal = OverviewFatalReason;
type Query = OverviewStdinInput;

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Pins {
    pub(super) app_base: String,
    pub(super) profile_dir: String,
    pub(super) data: String,
    pub(super) runtime_base: String,
    pub(super) runtime_dir: String,
    pub(super) daemon_lock: String,
    pub(super) workspace: String,
}

impl Pins {
    fn capture(store: &Store, ctrl: &OverviewControl) -> Result<Self, Failure> {
        let (u, f) = store.identities().ok_or(Failure::Invalid)?;
        let [d, r, i, l, w] = ctrl.pinned_objects();
        Ok(Self {
            app_base: u.into(),
            profile_dir: f.into(),
            data: d.into(),
            runtime_base: r.into(),
            runtime_dir: i.into(),
            daemon_lock: l.into(),
            workspace: w.into(),
        })
    }
    pub(super) fn valid_key(s: &str) -> bool {
        let Some((a, b)) = s.split_once(':') else {
            return false;
        };
        let (Ok(volume), Ok(object)) = (u64::from_str_radix(a, 16), u128::from_str_radix(b, 16))
        else {
            return false;
        };
        if cfg!(windows) {
            *s == format!("{volume:x}:{object:032x}")
        } else {
            object <= u128::from(u64::MAX) && *s == format!("{volume:x}:{object:x}")
        }
    }
    fn valid(&self) -> bool {
        [
            &self.app_base,
            &self.profile_dir,
            &self.data,
            &self.runtime_base,
            &self.runtime_dir,
            &self.daemon_lock,
            &self.workspace,
        ]
        .into_iter()
        .all(|s| Self::valid_key(s))
    }
}

#[derive(Serialize)]
pub(super) struct Profile {
    pub(super) version: u8,
    pub(super) target: Query,
    pub(super) client: Client,
    pub(super) pins: Pins,
}
impl Profile {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, Failure> {
        // Keep the original target bytes. A Value round trip would silently
        // collapse duplicate keys and lose the nested v1 input size limit.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire<'a> {
            version: u8,
            #[serde(borrow)]
            target: &'a RawValue,
            client: Client,
            pins: &'a RawValue,
        }
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(Failure::Invalid);
        }
        let wire: Wire = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid)?;
        if wire.version != 1 || wire.client == Client::Unknown || !wire.pins.get().starts_with('{')
        {
            return Err(Failure::Invalid);
        }
        let target =
            Query::parse_strict(wire.target.get().as_bytes()).map_err(|_| Failure::Invalid)?;
        let pins: Pins = serde_json::from_str(wire.pins.get()).map_err(|_| Failure::Invalid)?;
        if !pins.valid() || !overview::valid_paths(&target) {
            return Err(Failure::Invalid);
        }
        Ok(Self {
            version: 1,
            target,
            client: wire.client,
            pins,
        })
    }
}

#[derive(Serialize)]
pub(super) struct ReaderSummary {
    pub(super) remaining_ms: Option<u64>,
    pub(super) reissue_eligible: bool,
    pub(super) next: &'static str,
}

pub(super) struct Outcome {
    pub(super) code: u8,
    pub(super) binding: &'static str,
    pub(super) reasons: Vec<String>,
    pub(super) client: Option<Client>,
    pub(super) reader: Option<ReaderSummary>,
}
impl Outcome {
    fn error(code: u8, binding: &'static str, reason: &'static str) -> Self {
        Self {
            code,
            binding,
            reasons: vec![reason.into()],
            client: None,
            reader: None,
        }
    }
    fn fatal(reason: Fatal) -> Self {
        Self::error(1, "unknown", reason.as_str())
    }
    fn invalid() -> Self {
        Self::error(2, "unknown", "invalid_input")
    }
    fn finish(self, action: &str, json: bool) -> ExitCode {
        let result = match self.code {
            0 => "observed",
            2 => "invalid",
            3 => "attention",
            _ => "unavailable",
        };
        let line = if json {
            let mut obj = serde_json::json!({"version":1,"action":action,"result":result,"binding":self.binding,"client":self.client,"reasons":self.reasons,"unobserved":OverviewUnobservedSection::unknown()});
            if action == "status"
                && let Some(reader) = &self.reader
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("reader".into(), serde_json::json!(reader));
            }
            obj.to_string()
        } else {
            let message = match (self.code, self.reasons.first().map(String::as_str)) {
                (0, _) => {
                    if action == "status"
                        && let Some(reader) = &self.reader
                    {
                        let rem = reader
                            .remaining_ms
                            .map(|ms| format!("{}s", ms / 1000))
                            .unwrap_or_else(|| "unknown".into());
                        let can = if reader.reissue_eligible {
                            "是"
                        } else {
                            "否"
                        };
                        return if writeln!(
                            io::stdout().lock(),
                            "{result}  目标与读方登记相符（采样剩余 {rem}，可换证：{can}，下一步：{}），使用前仍须核对客户端和审批。",
                            reader.next
                        )
                        .is_err()
                        {
                            ExitCode::FAILURE
                        } else {
                            ExitCode::from(self.code)
                        };
                    }
                    "目标与读方登记相符，使用前仍须核对客户端和审批。"
                }
                (2, _) => "参数或输入无效，请核对命令与 v1 输入。",
                (_, Some("profile_publish_unknown")) => {
                    "保存结果未确认，只用 daily status 对账，不要重发或删除档案。"
                }
                (_, Some("profile_missing")) => "未保存目标，请由受信管理端核对后首次保存。",
                (_, Some("binding_changed")) => "绑定冲突，请核对启动记录和已有档案，未自动切换。",
                (_, Some("reader_expired")) => {
                    "只读凭据已过期（可换证），请退出旧桥并执行 daily reissue --confirm。"
                }
                (_, Some("reissue_pending")) => {
                    "存在未决换证意图，请执行 daily reconcile --confirm 收尾，禁止重发。"
                }
                (3, _) => "读方条件不满足，请核对授权、凭据与交付记录。",
                _ => "无法确认目标，请核对本地档案和服务状态。",
            };
            format!("{result} {} {message}", self.reasons.join(","))
        };
        if line.len() >= 4096 || writeln!(io::stdout().lock(), "{line}").is_err() {
            return ExitCode::FAILURE;
        }
        ExitCode::from(self.code)
    }
}

impl From<Failure> for Outcome {
    fn from(e: Failure) -> Self {
        match e {
            Failure::PublishUnknown => Self::error(1, "unknown", "profile_publish_unknown"),
            Failure::Conflict => Self::error(3, "conflict", "binding_changed"),
            Failure::Timeout => Self::fatal(Fatal::Timeout),
            Failure::Invalid => Self::error(1, "unknown", "profile_invalid"),
        }
    }
}

pub(super) fn dispatch() -> Option<ExitCode> {
    let entry = Instant::now();
    let deadline = entry + Duration::from_secs(5);
    let raw: Vec<_> = env::args_os().skip(1).collect();
    let args: Vec<_> = raw.iter().map(|s| s.as_encoded_bytes()).collect();
    if args.first() == Some(&b"__daily-resume-child".as_slice()) {
        return Some(park::resume::dispatch(&args, false, entry, true));
    }
    let mut i = 0;
    loop {
        match *args.get(i)? {
            b"daily" => break,
            b"--data-dir" | b"--runtime-dir" | b"--credential-backend" => {
                // A global option value may itself be a valid command name.
                if args.get(i + 1) == Some(&b"daily".as_slice())
                    && !args[i + 2..]
                        .iter()
                        .any(|a| overview::OTHER_SUBCOMMANDS.contains(a) || *a == b"overview")
                {
                    i += 1;
                } else {
                    i += 2;
                }
            }
            arg if arg == b"overview" || overview::OTHER_SUBCOMMANDS.contains(&arg) => return None,
            _ => i += 1,
        }
    }
    let json = overview::json_requested();
    if let Some(code) = park::resume::shared::dispatch(&args, i, json, entry) {
        return Some(code);
    }
    let action = match args.get(i + 1).copied() {
        Some(b"status") => "status",
        Some(b"remember") => "remember",
        Some(b"reissue") => return Some(park::reissue::dispatch(&args, json, entry)),
        Some(b"reconcile") => return Some(park::resume::reconcile::dispatch(&args, json, entry)),
        Some(b"resume") => return Some(park::resume::dispatch(&args, json, entry, false)),
        Some(b"park") => return Some(park::dispatch(&args, "park", json, entry)),
        Some(b"parked") => return Some(park::dispatch(&args, "parked", json, entry)),
        _ => "unknown",
    };
    let valid = matches!(
        args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(&args),
        [b"daily", b"status"]
            | [b"daily", b"remember", b"--stdin", b"--confirm"]
            | [b"daily", b"remember", b"--confirm", b"--stdin"]
    );
    if !valid {
        return Some(Outcome::invalid().finish(action, json));
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Some(Outcome::fatal(Fatal::RuntimeUnavailable).finish(action, json));
    };
    let result = runtime
        .block_on(execute(action == "remember", deadline))
        .unwrap_or_else(|out| out);
    runtime.shutdown_background();
    // No pending publisher survives execute. Preserve ambiguity if time ran
    // out between the last confirmation and producing the operator report.
    let result = if Instant::now() >= deadline && result.code != 2 {
        if result.binding == "created"
            || result
                .reasons
                .first()
                .is_some_and(|r| r == "profile_publish_unknown")
        {
            Failure::PublishUnknown.into()
        } else {
            Failure::Timeout.into()
        }
    } else {
        result
    };
    Some(result.finish(action, json))
}

fn check_time(deadline: Instant) -> Result<(), Outcome> {
    if Instant::now() >= deadline {
        Err(Failure::Timeout.into())
    } else {
        Ok(())
    }
}
async fn execute(remember: bool, deadline: Instant) -> Result<Outcome, Outcome> {
    let explicit = if remember {
        if io::stdin().is_terminal() {
            return Err(Outcome::invalid());
        }
        let bytes = overview::read_stdin_bounded(deadline)
            .await
            .map_err(|e| match e {
                StdinFailure::InvalidInput => Outcome::invalid(),
                StdinFailure::Fatal(reason) => Outcome::fatal(reason),
            })?;
        let q = Query::parse_strict(&bytes).map_err(|_| Outcome::invalid())?;
        if !overview::valid_paths(&q) {
            return Err(Outcome::invalid());
        }
        Some(q)
    } else {
        None
    };
    let mut store = Store::open()?;
    if store.load_daily_state().is_err() || store.has_conflicting_state() {
        return Err(Outcome::error(1, "unknown", "resume_record_invalid"));
    }
    if store.delivery_pending().is_some() {
        return Err(Outcome::error(3, "unknown", "pending"));
    }
    if store.reissue_pending().is_some() {
        return if !remember {
            Ok(park::reissue::pending_status(&store, deadline).await)
        } else {
            Err(Outcome::error(3, "unknown", "pending"))
        };
    }
    if store.pending().is_some() {
        return if !remember {
            Ok(park::resume::pending_status(&store, deadline).await)
        } else {
            Err(Outcome::error(3, "unknown", "pending"))
        };
    }
    let saved = store.bytes().map(Profile::parse).transpose()?;
    check_time(deadline)?;
    let Some(query) = saved.as_ref().map(|p| &p.target).or(explicit.as_ref()) else {
        return Err(Outcome::error(1, "absent", "profile_missing"));
    };
    if let Some(p) = &saved
        && (explicit.as_ref().is_some_and(|q| q != query)
            || store.identities() != Some((&p.pins.app_base, &p.pins.profile_dir)))
    {
        store.verify_daily_state()?;
        check_time(deadline)?;
        return Err(Failure::Conflict.into());
    }
    let expected = saved.as_ref().map(|p| {
        let pins = &p.pins;
        [
            pins.data.as_str(),
            &pins.runtime_base,
            &pins.runtime_dir,
            &pins.daemon_lock,
            &pins.workspace,
        ]
    });
    let opened = OverviewControl::open_binding_before(query, expected, deadline).await;
    store.verify_daily_state()?;
    check_time(deadline)?;
    let ctrl = opened.map_err(|reason| {
        if reason == Fatal::TargetChanged {
            Outcome::from(Failure::Conflict)
        } else {
            Outcome::fatal(reason)
        }
    })?;
    let paths = ctrl.paths();
    let [data, runtime, _, _, workspace] = ctrl.pinned_objects();
    let runtime_base = paths.runtime_dir.parent().ok_or(Failure::Invalid)?;
    let targets = [
        (paths.data_dir.as_path(), data),
        (runtime_base, runtime),
        (ctrl.workspace_root(), workspace),
    ];
    store.separated(targets)?;
    store.verify_daily_state()?;
    check_time(deadline)?;
    let binding = if saved.is_some() {
        "existing"
    } else {
        "absent"
    };

    // On control 1.5 / v14, prefer the exact `daily-reader/v1` projection so >32
    // credential history never causes false rejections and exact selector matching is enforced.
    let mut reader_summary: Option<ReaderSummary> = None;
    let client = if ctrl.control_protocol_version() == mnemosyne_protocol::CONTROL_PROTOCOL_VERSION
    {
        let local_data = paths.data_dir.clone();
        let local_ws = ctrl.workspace_root().to_path_buf();
        let local_ws_key = ctrl.workspace_object_key().to_owned();
        let p_id = query.project_id;
        let w_id = query.workspace_id;
        let s_id = query.principal_id;
        let local = tokio::time::timeout_at(
            deadline,
            tokio::task::spawn_blocking(move || {
                crate::workspace_config::observe::observe_local(
                    &local_data,
                    &local_ws,
                    &local_ws_key,
                    p_id,
                    w_id,
                    s_id,
                )
            }),
        )
        .await
        .map_err(|_| Outcome::fatal(Fatal::Timeout))?
        .map_err(|_| Outcome::fatal(Fatal::RuntimeUnavailable))?;

        let local_ready = local.receipt == OverviewReceiptState::Matched
            && local.role == OverviewRoleKind::Read
            && local.files == OverviewFilesState::Matched
            && local.client != Client::Unknown
            && saved
                .as_ref()
                .map(|p| p.client)
                .is_none_or(|c| c == local.client);

        let installed_selector = if local_ready {
            crate::workspace_config::installed_reader(
                ctrl.workspace_root(),
                &paths.data_dir,
                runtime_base,
                local.client,
            )
        } else {
            None
        };

        if let Some(selector) = installed_selector {
            let delivery_binding = crate::workspace_config::compute_reader_delivery_binding(
                query.project_id,
                query.workspace_id,
                query.principal_id,
                ctrl.workspace_object_key(),
            )
            .ok_or_else(|| Outcome::fatal(Fatal::UnsafeTarget))?;
            let req_id = uuid::Uuid::new_v4();
            let proof_in = encode_workspace_proof_input(
                req_id,
                query.project_id,
                query.workspace_id,
                ctrl.workspace_canonical_path(),
                ctrl.workspace_object_key(),
            )
            .ok_or_else(|| Outcome::fatal(Fatal::UnsafeTarget))?;
            let mut proof_hex = String::with_capacity(64);
            for b in <sha2::Sha256 as sha2::Digest>::digest(&proof_in) {
                use std::fmt::Write as _;
                let _ = write!(&mut proof_hex, "{b:02x}");
            }
            let facts = ctrl
                .daily_reader(
                    req_id,
                    query.project_id,
                    query.workspace_id,
                    query.principal_id,
                    selector,
                    proof_hex,
                    delivery_binding,
                    deadline,
                )
                .await
                .map_err(Outcome::fatal)?;
            store.verify_daily_state()?;
            ctrl.verify_unchanged().map_err(Outcome::fatal)?;
            store.separated(targets)?;
            check_time(deadline)?;
            match facts.status {
                mnemosyne_protocol::daily_reader::DailyReaderStatus::Active => {
                    reader_summary = Some(ReaderSummary {
                        remaining_ms: facts.remaining_ms_at_sample,
                        reissue_eligible: facts.reissue_eligible,
                        next: "none",
                    });
                    local.client
                }
                mnemosyne_protocol::daily_reader::DailyReaderStatus::Expired => {
                    return Err(Outcome {
                        code: 3,
                        binding,
                        reasons: vec!["reader_expired".into()],
                        client: None,
                        reader: Some(ReaderSummary {
                            remaining_ms: Some(0),
                            reissue_eligible: facts.reissue_eligible,
                            next: if facts.reissue_eligible {
                                "reissue"
                            } else {
                                "inspect"
                            },
                        }),
                    });
                }
                mnemosyne_protocol::daily_reader::DailyReaderStatus::Blocked => {
                    return Err(Outcome {
                        code: 3,
                        binding,
                        reasons: facts.reasons,
                        client: None,
                        reader: Some(ReaderSummary {
                            remaining_ms: facts.remaining_ms_at_sample,
                            reissue_eligible: facts.reissue_eligible,
                            next: "inspect",
                        }),
                    });
                }
            }
        } else {
            // Delivery not ready yet: fall back to E.2 overview to report exact missing/scope/clock/delivery reasons.
            let report = overview::observe(query, &ctrl, deadline).await;
            store.verify_daily_state()?;
            check_time(deadline)?;
            if matches!(
                report.result,
                OverviewResultKind::Complete | OverviewResultKind::Partial
            ) {
                ctrl.verify_unchanged().map_err(Outcome::fatal)?;
                store.separated(targets)?;
                check_time(deadline)?;
            }
            qualify(report, saved.as_ref().map(|p| p.client), binding)?
        }
    } else {
        // Explicit 1.4/v13 compatibility observation path.
        let report = overview::observe(query, &ctrl, deadline).await;
        store.verify_daily_state()?;
        check_time(deadline)?;
        if matches!(
            report.result,
            OverviewResultKind::Complete | OverviewResultKind::Partial
        ) {
            ctrl.verify_unchanged().map_err(Outcome::fatal)?;
            store.separated(targets)?;
            check_time(deadline)?;
        }
        qualify(report, saved.as_ref().map(|p| p.client), binding)?
    };
    if saved.is_none() {
        store
            .prepare(deadline.into_std())
            .map_err(|e| timed(e, deadline))?;
        store.separated(targets)?;
        let profile = Profile {
            version: 1,
            target: query.clone(),
            client,
            pins: Pins::capture(&store, &ctrl)?,
        };
        let bytes = serde_json::to_vec(&profile).map_err(|_| Failure::Invalid)?;
        Profile::parse(&bytes)?;
        check_time(deadline)?;
        store
            .publish(bytes, deadline.into_std(), |current| {
                ctrl.verify_unchanged().is_ok() && current.separated(targets).is_ok()
            })
            .map_err(|e| timed(e, deadline))?;
    }
    Ok(Outcome {
        code: 0,
        binding: if saved.is_some() {
            "existing"
        } else {
            "created"
        },
        reasons: vec![],
        client: Some(client),
        reader: reader_summary,
    })
}

fn timed(e: Failure, deadline: Instant) -> Outcome {
    if e != Failure::PublishUnknown && Instant::now() >= deadline {
        Failure::Timeout.into()
    } else {
        e.into()
    }
}

pub(super) fn qualify(
    report: OverviewCliReport,
    expected: Option<Client>,
    binding: &'static str,
) -> Result<Client, Outcome> {
    match report.result {
        OverviewResultKind::Partial => {
            return Err(Outcome {
                code: 3,
                binding,
                reasons: report.reasons,
                client: None,
                reader: None,
            });
        }
        OverviewResultKind::Complete => {}
        _ => {
            return Err(Outcome {
                code: 1,
                binding: "unknown",
                reasons: report.reasons,
                client: None,
                reader: None,
            });
        }
    }
    let facts = report
        .server
        .ok_or_else(|| Outcome::fatal(Fatal::InvalidResponse))?
        .facts;
    let mut reasons = Vec::new();
    if facts.project != OverviewProjectState::Registered
        || facts.workspace != OverviewWorkspaceState::Matched
        || facts.subject != OverviewSubjectState::Agent
        || facts.grant != OverviewGrantState::Read
        || facts.other_grants != OverviewOtherGrants::No
    {
        reasons.push("scope_mismatch".into());
    }
    if facts.clock != OverviewClockState::Available
        || !facts.credentials.is_some_and(|c| {
            c.state == OverviewCountState::Known
                && c.active == Some(1)
                && c.undetermined == Some(0)
                && c.pending == Some(0)
        })
    {
        reasons.push("credential_mismatch".into());
    }
    if !matches!(
        (facts.protection, facts.permit.map(|p| p.state)),
        (
            OverviewProtectionState::Disabled,
            Some(OverviewPermitState::NotApplicable)
        ) | (
            OverviewProtectionState::Enabled,
            Some(OverviewPermitState::NoneVisible)
        )
    ) {
        reasons.push("permit_mismatch".into());
    }
    if let Some(local) = report.local
        && local.receipt == OverviewReceiptState::Matched
        && local.role == OverviewRoleKind::Read
        && local.files == OverviewFilesState::Matched
        && local.client != Client::Unknown
        && expected.is_none_or(|c| c == local.client)
    {
        if reasons.is_empty() {
            return Ok(local.client);
        }
    } else {
        reasons.push("delivery_mismatch".into());
    }
    Err(Outcome {
        code: 3,
        binding,
        reasons,
        client: None,
        reader: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_priority() {
        let expired = Instant::now();
        assert_eq!(timed(Failure::Conflict, expired).reasons, ["timeout"]);
        assert_eq!(
            timed(Failure::PublishUnknown, expired).reasons,
            ["profile_publish_unknown"]
        );
        assert_eq!(
            timed(Failure::Conflict, expired + Duration::from_secs(5)).code,
            3
        );
    }

    fn baseline() -> (OverviewServerSection, OverviewLocalSection) {
        let facts = ServerFacts {
            project: OverviewProjectState::Registered,
            workspace: OverviewWorkspaceState::Matched,
            subject: OverviewSubjectState::Agent,
            grant: OverviewGrantState::Read,
            other_grants: OverviewOtherGrants::No,
            credentials: Some(OverviewCredentials {
                state: OverviewCountState::Known,
                active: Some(1),
                expired: Some(0),
                revoked: Some(31),
                undetermined: Some(0),
                pending: Some(0),
            }),
            protection: OverviewProtectionState::Enabled,
            clock: OverviewClockState::Available,
            permit: Some(OverviewPermit::state_only(OverviewPermitState::NoneVisible)),
        };
        (
            OverviewServerSection {
                instance: OverviewInstanceMatch::Matched,
                control: mnemosyne_protocol::CONTROL_PROTOCOL_VERSION.into(),
                backend: OverviewBackend::File,
                storage: OverviewStorageSection {
                    state: OverviewStorageState::Healthy,
                    schema: OVERVIEW_SCHEMA_VERSION,
                    integrity: true,
                    foreign_keys: true,
                    wal: true,
                },
                facts,
            },
            OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: Client::Codex,
                role: OverviewRoleKind::Read,
                files: OverviewFilesState::Matched,
            },
        )
    }

    #[test]
    fn complete_is_insufficient_and_partial_preserves_only_e2_reasons() {
        let (server, local) = baseline();
        let project = |s: OverviewServerSection, l: OverviewLocalSection| {
            let report = OverviewCliReport::from_observations(s, Some(l)).unwrap();
            qualify(report, Some(Client::Codex), "existing")
                .err()
                .map(|o| {
                    assert_eq!(o.code, 3);
                    assert!(o.client.is_none());
                    o.reasons
                })
                .unwrap_or_default()
        };
        assert!(project(server.clone(), local.clone()).is_empty());
        let mut s = server.clone();
        s.facts.credentials = Some(OverviewCredentials::unknown());
        assert_eq!(project(s, local.clone()), ["credential_limit"]);
        let mut s = server.clone();
        s.facts.credentials.as_mut().unwrap().pending = Some(1);
        assert_eq!(project(s, local.clone()), ["pending_issuance"]);
        let mut s = server.clone();
        s.facts.other_grants = OverviewOtherGrants::Yes;
        assert_eq!(project(s, local.clone()), ["other_grants"]);
        let mut s = server.clone();
        let c = s.facts.credentials.as_mut().unwrap();
        c.active = Some(0);
        c.expired = Some(1);
        assert_eq!(project(s, local.clone()), ["credential_mismatch"]);
        let mut l = local.clone();
        l.client = Client::Antigravity;
        assert_eq!(project(server.clone(), l), ["delivery_mismatch"]);
        for state in [OverviewFilesState::Drift, OverviewFilesState::Unknown] {
            let mut l = local.clone();
            l.files = state;
            assert_eq!(project(server.clone(), l), ["files_unverified"]);
        }
        assert_eq!(
            project(server.clone(), OverviewLocalSection::other()),
            ["receipt_unverified"]
        );
        let mut s = server;
        s.facts.grant = OverviewGrantState::Write;
        s.facts.permit = Some(OverviewPermit::state_only(OverviewPermitState::Expired));
        let mut l = local;
        l.role = OverviewRoleKind::Write;
        assert_eq!(
            project(s, l),
            ["scope_mismatch", "permit_mismatch", "delivery_mismatch"]
        );
    }
}
