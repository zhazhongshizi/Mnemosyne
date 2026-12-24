//! Protocol v2 local roster. The project grant is still checked by the service.
use super::*;
use crate::daily::Query;
use crate::workspace_config::shared as delivery;
use OverviewClientKind as Client;
use mnemosyne_platform::endpoint::PublicationPin;
use mnemosyne_protocol::overview::OverviewUnobservedSection;

use super::super::reissue::{verify_new_reader_slot, verify_old_slot_ready_for_cleanup};
use mnemosyne_bridge::control::BoundReaders;
use mnemosyne_protocol::daily_readers::*;

#[path = "shared_change.rs"]
mod change;
#[path = "shared_resume.rs"]
mod startup;
pub(super) use change::maintenance;
pub(super) use startup::child_arm;
const INVALID: &str = "invalid_input";
const INSPECT: &str = "record_invalid";
const UNKNOWN: &str = "outcome_unknown";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    client: Client,
    principal_id: Uuid,
}
fn valid_members(list: &[Member]) -> bool {
    matches!(list.len(), 1 | 2)
        && list
            .iter()
            .all(|m| !m.principal_id.is_nil() && m.client != Client::Unknown)
        && list.windows(2).all(|m| {
            m[0].client == Client::Codex
                && m[1].client == Client::Antigravity
                && m[0].principal_id != m[1].principal_id
        })
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Roster {
    version: u8,
    data_dir: String,
    runtime_dir: String,
    backend: OverviewBackend,
    expected_instance: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    workspace_root: String,
    pins: Pins,
    members: Vec<Member>,
}
fn strict<T: Serialize + serde::de::DeserializeOwned>(raw: &[u8]) -> R<T> {
    let value: T = serde_json::from_slice(raw).map_err(|_| INSPECT)?;
    if encode(&value)? != raw {
        return Err(INSPECT);
    }
    Ok(value)
}
impl Roster {
    fn parse(raw: &[u8]) -> R<Self> {
        let t: Self = strict(raw)?;
        require(
            t.version == 2
                && valid_members(&t.members)
                && t.pins.valid()
                && t.backend == OverviewBackend::File,
        )?;
        let q = t.query(t.members[0].principal_id);
        require(Query::parse_strict(&encode(&q)?).is_ok() && overview::valid_paths(&q))?;
        Ok(t)
    }
    fn from_single(p: Profile) -> R<Self> {
        let q = p.target;
        let roster = Self {
            version: 2,
            data_dir: q.data_dir,
            runtime_dir: q.runtime_dir,
            backend: q.backend,
            expected_instance: q.expected_instance,
            project_id: q.project_id,
            workspace_id: q.workspace_id,
            workspace_root: q.workspace_root,
            pins: p.pins,
            members: vec![Member {
                client: p.client,
                principal_id: q.principal_id,
            }],
        };
        Self::parse(&encode(&roster)?)
    }
    fn query(&self, principal_id: Uuid) -> Query {
        Query {
            version: 1,
            data_dir: self.data_dir.clone(),
            runtime_dir: self.runtime_dir.clone(),
            backend: self.backend,
            expected_instance: self.expected_instance,
            project_id: self.project_id,
            workspace_id: self.workspace_id,
            workspace_root: self.workspace_root.clone(),
            principal_id,
        }
    }
    fn first(&self) -> Query {
        self.query(self.members[0].principal_id)
    }
    fn selected(&self, client: Option<Client>) -> R<Member> {
        if client.is_none() && self.members.len() != 1 {
            return Err(INVALID);
        }
        self.members
            .iter()
            .find(|m| client.is_none_or(|c| c == m.client))
            .copied()
            .ok_or(INVALID)
    }
    fn open(&self, s: &Store) -> R<Site> {
        require(s.identities() == Some((&self.pins.app_base, &self.pins.profile_dir)))?;
        Site::with_target(
            s,
            Profile {
                version: 2,
                client: self.members[0].client,
                target: self.first(),
                pins: self.pins.clone(),
            },
        )
    }
    fn binding(&self, principal: Uuid) -> R<String> {
        crate::workspace_config::compute_reader_delivery_binding(
            self.project_id,
            self.workspace_id,
            principal,
            &self.pins.workspace,
        )
        .ok_or(BAD)
    }
}

fn load() -> R<Store> {
    let mut s = Store::open().map_err(|_| BAD)?;
    s.load_daily_state().map_err(|_| INSPECT)?;
    if s.has_conflicting_state() || s.upgrade_handoff_bytes().is_some() {
        return Err(INSPECT);
    }
    Ok(s)
}

pub(crate) fn managed_target(data: &Path, runtime: &Path, client: Client) -> R<Query> {
    let s = load()?;
    let t = Roster::parse(s.bytes().ok_or(BAD)?)?;
    require(s.pending().is_none() && s.handoff_bytes().is_none())?;
    if s.delivery_pending().is_some() || s.reissue_pending().is_some() {
        change::allow_bridge(&s, client)?;
    }
    let member = t.selected(Some(client))?;
    let site = t.open(&s)?;
    require(
        managed_key(data, true).as_ref().ok() == Some(&t.pins.data)
            && managed_key(runtime, true).as_ref().ok() == Some(&t.pins.runtime_base)
            && fs::canonicalize(data).map_err(|_| BAD)? == site.paths.data_dir
            && fs::canonicalize(runtime).map_err(|_| BAD)? == site.r,
    )?;
    s.verify_daily_state().map_err(|_| BAD)?;
    Ok(t.query(member.principal_id))
}

struct Command {
    action: &'static str,
    client: Option<Client>,
    confirm: bool,
    reissue: bool,
}
impl Command {
    fn parse(raw: &[&[u8]]) -> R<Self> {
        let [b"daily", verb, rest @ ..] = raw.strip_prefix(&[b"--json".as_slice()]).unwrap_or(raw)
        else {
            return Err(INVALID);
        };
        let action = match *verb {
            b"add" => "add",
            b"remove" => "remove",
            b"reissue" => "reissue",
            b"park" => "park",
            b"parked" => "parked",
            b"resume" => "resume",
            b"status" => "status",
            b"reconcile" => "reconcile",
            _ => return Err(INVALID),
        };
        let mut args = rest.iter().copied();
        let mut client = None;
        let mut confirm = false;
        let mut reissue = false;
        while let Some(arg) = args.next() {
            match arg {
                b"--client" if client.is_none() => {
                    client = Some(match args.next() {
                        Some(b"codex") => Client::Codex,
                        Some(b"antigravity") => Client::Antigravity,
                        _ => return Err(INVALID),
                    })
                }
                b"--confirm" if !confirm => confirm = true,
                b"--reissue" if !reissue && action == "resume" => reissue = true,
                _ => return Err(INVALID),
            }
        }
        let ok = match action {
            "add" | "remove" => client.is_some(),
            "reissue" => confirm,
            "resume" => confirm && (reissue || client.is_none()),
            "park" | "reconcile" => confirm && client.is_none(),
            _ => !confirm && client.is_none(),
        };
        if !ok {
            return Err(INVALID);
        }
        Ok(Self {
            action,
            client,
            confirm,
            reissue,
        })
    }
}

#[derive(Serialize)]
struct Row {
    client: Client,
    authorization: &'static str,
    delivery: &'static str,
    remaining_ms: Option<u64>,
    next: &'static str,
}
#[derive(Serialize)]
struct Report {
    version: u8,
    action: &'static str,
    operation: &'static str,
    result: &'static str,
    reason: &'static str,
    service: &'static str,
    activated: bool,
    pending: bool,
    client: Option<Client>,
    members: Vec<Row>,
    next: &'static str,
    db_revoked: Option<bool>,
    files_cleaned: Option<bool>,
    approved_ttl_seconds: Option<u32>,
    unobserved: OverviewUnobservedSection,
}
impl Report {
    fn new(action: &'static str) -> Self {
        Self {
            version: 2,
            action,
            operation: action,
            result: "unknown",
            reason: FAIL,
            service: "unknown",
            activated: false,
            pending: false,
            client: None,
            members: Vec::new(),
            next: "inspect",
            db_revoked: None,
            files_cleaned: None,
            approved_ttl_seconds: None,
            unobserved: OverviewUnobservedSection::unknown(),
        }
    }
    fn finish(mut self, outcome: R<()>, json: bool) -> ExitCode {
        let code = match outcome {
            Ok(()) => 0,
            Err(e) => {
                self.reason = e;
                let code = match e {
                    INVALID => 2,
                    BAD
                    | CONFIG
                    | "publication_changed"
                    | "pending"
                    | "reader_not_ready"
                    | "reader_expired"
                    | "partial"
                    | "busy"
                    | "offline_progressed"
                    | "old_slot_changed"
                    | "old_slot_cleanup_failed"
                    | "new_slot_missing"
                    | "legacy_reader"
                    | "unsupported_backend"
                    | "not_parked"
                    | "already_parked"
                    | "management_rejected" => 3,
                    _ => 1,
                };
                self.result = match code {
                    2 => "invalid",
                    3 => "attention",
                    _ => "unknown",
                };
                self.next = match code {
                    2 => "check_input",
                    _ if self.activated => "status",
                    _ if self.pending => "reconcile",
                    _ if e == "reader_expired" && self.service == "parked" => "resume_reissue",
                    _ if e == "reader_expired" && self.service == "running" => "reissue",
                    _ => "inspect",
                };
                code
            }
        };
        let line = if json {
            serde_json::json!(self).to_string()
        } else {
            let mut line = format!(
                "{}  服务 {}  {}  {}  下一步 {}",
                self.action, self.service, self.result, self.reason, self.next
            );
            if self.activated {
                line.push_str("  已启动，请勿再次启动。")
            }
            if self.db_revoked == Some(true) && self.files_cleaned == Some(false) {
                line.push_str("  已撤权，文件清理未确认。")
            }
            if self.operation == "add" && self.result == "preview" {
                line.push_str("  将在同一项目创建独立只读身份，期限不超过 86400 秒。首次转换请关闭两端旧桥，确认后重新加载。")
            }
            if self.operation == "remove" && self.result == "preview" {
                line.push_str("  仅撤销所选端的读取授权，清理匹配文件，保留工作区登记和另一端。")
            }
            for m in &self.members {
                line.push_str(&format!(
                    "\n{:?}  授权 {}  配置 {}  剩余 {}  下一步 {}  App 加载和审批未知",
                    m.client,
                    m.authorization,
                    m.delivery,
                    m.remaining_ms
                        .map_or("unknown".to_owned(), |ms| format!("{}s", ms / 1000)),
                    m.next
                ))
            }
            line
        };
        if line.len() >= 4096 || writeln!(io::stdout().lock(), "{line}").is_err() {
            return ExitCode::FAILURE;
        }
        ExitCode::from(code)
    }
}
pub(in crate::daily) fn dispatch(
    args: &[&[u8]],
    i: usize,
    json: bool,
    entry: Instant,
) -> Option<ExitCode> {
    let force = matches!(args.get(i + 1).copied(), Some(b"add" | b"remove"))
        || args.contains(&b"--client".as_slice());
    if !force {
        let mut s = Store::open().ok()?;
        if Roster::parse(s.bytes()?).is_err()
            && (s.load_daily_state().is_err() || s.delivery_pending().is_none())
        {
            return None;
        }
    }
    let Ok(cmd) = Command::parse(args) else {
        return Some(Report::new("invalid").finish(Err(INVALID), json));
    };
    let mut report = Report::new(cmd.action);
    report.client = cmd.client;
    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return Some(report.finish(Err(INVALID), json));
    }
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return Some(report.finish(Err(FAIL), json));
    };
    let total = match cmd.action {
        "park" => TOTAL,
        "resume" if cmd.reissue => REISSUE_RESUME_TOTAL,
        "resume" | "add" | "remove" | "reissue" => TOTAL,
        _ => Duration::from_secs(5),
    };
    let end = entry + total;
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let outcome=rt.block_on(async{
        let signal=tokio::spawn(async move{let _=tokio::signal::ctrl_c().await; flag.store(true,Ordering::Release);});
        tokio::select!{biased; _=signal=>Err(UNKNOWN),_=tokio::time::sleep_until(end)=>Err(UNKNOWN),r=execute(cmd,&mut report,entry,end,cancel)=>r}
    });
    rt.shutdown_background();
    Some(report.finish(outcome, json))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Installed {
    client: Client,
    principal_id: Uuid,
    selector: Uuid,
    slot_key: String,
    digest: String,
    matched: bool,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    receipt_key: String,
    receipt_sha256: String,
    members: Vec<Installed>,
}
impl Evidence {
    fn validate(&self, t: &Roster) -> R<()> {
        require(
            Pins::valid_key(&self.receipt_key)
                && is_lowercase_hex_64(&self.receipt_sha256)
                && self.members.len() == t.members.len()
                && self.members.iter().zip(&t.members).all(|(m, r)| {
                    m.client == r.client
                        && m.principal_id == r.principal_id
                        && !m.selector.is_nil()
                        && Pins::valid_key(&m.slot_key)
                        && is_lowercase_hex_64(&m.digest)
                })
                && self
                    .members
                    .windows(2)
                    .all(|m| m[0].selector != m[1].selector && m[0].slot_key != m[1].slot_key),
        )
    }
    fn inspect(t: &Roster) -> R<Self> {
        let snap = delivery::inspect(&t.first()).map_err(|_| CONFIG)?;
        let state = Self {
            receipt_key: snap.receipt_key,
            receipt_sha256: snap.receipt_sha256,
            members: snap
                .members
                .into_iter()
                .map(|m| Installed {
                    client: m.client,
                    principal_id: m.principal_id,
                    selector: m.selector,
                    slot_key: m.slot_key,
                    digest: m.digest,
                    matched: m.matched,
                })
                .collect(),
        };
        state.validate(t)?;
        Ok(state)
    }
    fn baseline(&self, other: &Self) -> bool {
        self.receipt_key == other.receipt_key
            && self.receipt_sha256 == other.receipt_sha256
            && self.members.len() == other.members.len()
            && self.members.iter().zip(&other.members).all(|(a, b)| {
                a.client == b.client
                    && a.principal_id == b.principal_id
                    && a.selector == b.selector
                    && a.slot_key == b.slot_key
                    && a.digest == b.digest
            })
    }
    fn current(&self, t: &Roster) -> bool {
        Self::inspect(t).is_ok_and(|now| {
            self.baseline(&now)
                && self
                    .members
                    .iter()
                    .zip(now.members)
                    .all(|(before, after)| !before.matched || after.matched)
        })
    }
    async fn sample(site: &Site, t: &Roster, end: Instant) -> R<Self> {
        let mut evidence = Self::inspect(t)?;
        // At most two independent read-only Git inspections share the same deadline.
        let check =
            |client| verify_readonly_installed_git_before(&site.w, &t.pins.workspace, client, end);
        match evidence.members.as_mut_slice() {
            [a, b] if a.matched && b.matched => {
                let (left, right) = tokio::join!(check(a.client), check(b.client));
                a.matched = left.is_ok();
                b.matched = right.is_ok();
            }
            members => {
                for m in members.iter_mut().filter(|m| m.matched) {
                    m.matched = check(m.client).await.is_ok();
                }
            }
        }
        live(end)?;
        require(evidence.current(t))?;
        Ok(evidence)
    }
    fn local_rows(&self) -> Vec<Row> {
        self.members
            .iter()
            .map(|m| Row {
                client: m.client,
                authorization: "unknown",
                delivery: if m.matched { "matched" } else { "drift" },
                remaining_ms: None,
                next: if m.matched { "resume" } else { "inspect" },
            })
            .collect()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Objects {
    profile_key: String,
    profile_sha256: String,
    config_lock_key: String,
    database_key: String,
    auth_key: String,
}
impl Objects {
    fn capture(site: &Site, s: &Store) -> R<Self> {
        site.pins(s)?;
        let p = &site.paths;
        Ok(Self {
            profile_key: s.profile_key().ok_or(BAD)?.into(),
            profile_sha256: s.profile_sha256().ok_or(BAD)?,
            config_lock_key: site.ck.clone(),
            database_key: inspect_existing_database_key(&p.data_dir, &p.db_file)
                .map_err(|_| BAD)?,
            auth_key: inspect_private_single_link_key(&p.secret_file).map_err(|_| BAD)?,
        })
    }
    fn matches(&self, site: &Site, s: &Store) -> bool {
        Self::capture(site, s).as_ref() == Ok(self)
    }
}
fn audit(site: &Site, t: &Roster, running: bool) -> R<()> {
    let mut historical = Vec::new();
    audit_data_with_roles(&site.paths.data_dir, running, |name, path| {
        let Some(hash) = name
            .strip_prefix("workspace-role-")
            .and_then(|n| n.strip_suffix(".json"))
        else {
            return false;
        };
        if !is_lowercase_hex_64(hash) {
            return false;
        }
        if t.members
            .iter()
            .any(|m| name == expected_role_file_name(m.principal_id))
        {
            return true;
        }
        let Ok((key, bytes, _)) = read_private_single_link_with_identity(path, 1024) else {
            return false;
        };
        if ![Client::Codex, Client::Antigravity]
            .into_iter()
            .any(|c| encode(&(t.project_id, c, OverviewRoleKind::Read)).as_ref() == Ok(&bytes))
        {
            return false;
        }
        historical.push((path.to_owned(), key));
        true
    })
    .map_err(|_| BAD)?;
    require(
        historical
            .into_iter()
            .all(|(p, k)| inspect_private_single_link_key(&p) == Ok(k)),
    )
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parked {
    version: u8,
    objects: Objects,
    shutdown_key: String,
    shutdown_sha256: String,
    delivery: Evidence,
}
impl Parked {
    fn check(&self, site: &Site, s: &Store, t: &Roster) -> R<()> {
        let paths = &site.paths;
        require(self.version == 2 && self.objects.matches(site, s))?;
        self.delivery.validate(t)?;
        audit(site, t, false)?;
        audit_runtime_dir_stopped(paths, Some(&self.objects.auth_key)).map_err(|_| BAD)?;
        require(
            matches!(inspect_shutdown_receipt(paths,t.expected_instance),ShutdownReceiptCheck::Clean{key,sha256} if key==self.shutdown_key && sha256==self.shutdown_sha256),
        )
    }
    fn read(site: &Site, s: &Store, t: &Roster) -> R<Self> {
        s.verify_daily_state().map_err(|_| BAD)?;
        let h: Self = strict(s.handoff_bytes().ok_or("not_parked")?)?;
        h.check(site, s, t)?;
        require(h.delivery.baseline(&Evidence::inspect(t)?))?;
        Ok(h)
    }
}
async fn control(site: &Site, s: &Store, t: &Roster, end: Instant) -> R<OverviewControl> {
    s.verify_daily_state().map_err(|_| BAD)?;
    site.pins(s)?;
    let x = &t.pins;
    let p = &site.paths;
    audit_runtime_dir_running(p, t.expected_instance).map_err(|_| BAD)?;
    let ep = read_endpoint_checked(p).map_err(|_| BAD)?;
    require(
        ep.instance_id == t.expected_instance
            && !ep.credential_revoked
            && ep.credential_backend
                == mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile,
    )?;
    let pin = PublicationPin::capture(p, &ep).ok_or(BAD)?;
    let mut ctrl = OverviewControl::open_binding_before(
        &t.first(),
        Some([
            &x.data,
            &x.runtime_base,
            &x.runtime_dir,
            &x.daemon_lock,
            &x.workspace,
        ]),
        end,
    )
    .await
    .map_err(|_| FAIL)?;
    ctrl.bind_publication(pin).map_err(|_| BAD)?;
    if ctrl.control_protocol_version() != CONTROL_PROTOCOL_VERSION {
        return Err("unsupported_backend");
    }
    ctrl.verify_unchanged().map_err(|_| BAD)?;
    site.pins(s)?;
    Ok(ctrl)
}
fn proof(ctrl: &OverviewControl, t: &Roster, req: Uuid) -> R<String> {
    Ok(sha256_lower_hex(
        &encode_workspace_proof_input(
            req,
            t.project_id,
            t.workspace_id,
            ctrl.workspace_canonical_path(),
            ctrl.workspace_object_key(),
        )
        .ok_or(BAD)?,
    ))
}

async fn execute(
    cmd: Command,
    r: &mut Report,
    entry: Instant,
    end: Instant,
    cancel: Arc<AtomicBool>,
) -> R<()> {
    let s = load()?;
    let raw = s.bytes().ok_or(BAD)?;
    let (t, convert) = match Roster::parse(raw) {
        Ok(t) => (t, false),
        Err(_) if cmd.action == "add" || s.delivery_pending().is_some() => (
            Roster::from_single(Profile::parse(raw).map_err(|_| INSPECT)?)?,
            true,
        ),
        Err(_) => return Err(INVALID),
    };
    if cmd.action == "reissue" || cmd.reissue {
        r.client = Some(t.selected(cmd.client)?.client);
    }
    r.pending =
        s.pending().is_some() || s.delivery_pending().is_some() || s.reissue_pending().is_some();
    if r.pending && cmd.action != "reconcile" {
        return Err("pending");
    }
    let site = t.open(&s)?;
    site.c.try_lock().map_err(|_| "busy")?;
    s.verify_daily_state().map_err(|_| BAD)?;
    match cmd.action {
        "status" => {
            if s.handoff_bytes().is_some() {
                r.service = "parked";
                return Err("already_parked");
            }
            let objects = Objects::capture(&site, &s)?;
            audit(&site, &t, true)?;
            let ctrl = control(&site, &s, &t, end).await?;
            let evidence = Evidence::sample(&site, &t, end).await?;
            let result = observe(&ctrl, &t, &evidence, r, end).await;
            require(
                objects.matches(&site, &s)
                    && evidence.current(&t)
                    && ctrl.verify_unchanged().is_ok(),
            )?;
            s.verify_daily_state().map_err(|_| BAD)?;
            result
        }
        "parked" => {
            let lock = original_lock(&site, &t)?;
            let h = Parked::read(&site, &s, &t)?;
            let current = Evidence::sample(&site, &t, end).await?;
            require(h.delivery.baseline(&current) && lock.verify())?;
            h.check(&site, &s, &t)?;
            r.service = "parked";
            r.result = "parked";
            r.reason = "verified";
            r.next = "resume";
            r.members = current.local_rows();
            if current.members.iter().any(|m| !m.matched) {
                return Err("partial");
            }
            Ok(())
        }
        "park" => park(s, site, t, r, entry, end, cancel).await,
        "resume" => {
            if cmd.reissue {
                change::offline(s, site, t, r, end, &cancel, false).await?;
                let s = load()?;
                let t = Roster::parse(s.bytes().ok_or(BAD)?)?;
                let site = t.open(&s)?;
                site.c.try_lock().map_err(|_| "busy")?;
                startup::parent(s, site, t, r, end.min(Instant::now() + TOTAL), &cancel).await
            } else {
                startup::parent(s, site, t, r, end, &cancel).await
            }
        }
        "reconcile" => {
            if s.pending().is_some() {
                return startup::reconcile(s, site, t, r, end, &cancel).await;
            }
            if !r.pending {
                if s.handoff_bytes().is_some() {
                    let _lock = original_lock(&site, &t)?;
                    Parked::read(&site, &s, &t)?;
                    r.service = "parked";
                    r.next = "parked"
                } else {
                    r.next = "status"
                }
                r.result = "unchanged";
                r.reason = "no_pending";
                return Ok(());
            }
            if s.handoff_bytes().is_some() {
                return change::offline(s, site, t, r, end, &cancel, true).await;
            }
            change::reconcile(s, site, t, r, end, &cancel).await
        }
        _ => change::online(s, site, t, convert, cmd, r, end, &cancel).await,
    }
}

fn original_lock(site: &Site, t: &Roster) -> R<ResumeLock> {
    ResumeLock::acquire(
        &site.paths.lock_file,
        &t.pins.daemon_lock,
        t.expected_instance,
    )
    .map_err(|e| {
        if e == ExistingLockError::Busy {
            "busy"
        } else {
            BAD
        }
    })
}

async fn park(
    mut s: Store,
    site: Site,
    t: Roster,
    r: &mut Report,
    entry: Instant,
    end: Instant,
    cancel: Arc<AtomicBool>,
) -> R<()> {
    if s.handoff_bytes().is_some() {
        return Err("already_parked");
    }
    let pre = entry + PARK_PREFLIGHT_BUDGET;
    audit(&site, &t, true)?;
    let ctrl = control(&site, &s, &t, pre).await?;
    let objects = Objects::capture(&site, &s)?;
    let evidence = Evidence::sample(&site, &t, pre).await?;
    match observe(&ctrl, &t, &evidence, r, pre).await {
        Ok(()) | Err("partial") => (),
        Err(e) => return Err(e),
    }
    let bound = BoundShutdown::from_overview(ctrl).map_err(|_| FAIL)?;
    let site = Arc::new(site);
    let check = {
        let site = site.clone();
        let t = t.clone();
        let evidence = evidence.clone();
        let objects = objects.clone();
        move || {
            let now = load().map_err(|_| OverviewFatalReason::UnsafeTarget)?;
            if now.inspect_strict_dir_entries() == Ok(HandoffPresence::Absent)
                && objects.matches(&site, &now)
                && evidence.current(&t)
                && audit(&site, &t, true).is_ok()
                && audit_runtime_dir_running(&site.paths, t.expected_instance).is_ok()
            {
                Ok(())
            } else {
                Err(OverviewFatalReason::TargetChanged)
            }
        }
    };
    live(pre)?;
    r.service = "unknown";
    r.next = "inspect";
    match bound
        .shutdown_once(
            check,
            cancel.clone(),
            Arc::new(AtomicBool::new(false)),
            pre,
            end,
        )
        .await
    {
        BoundShutdownOutcome::Acknowledged => {}
        BoundShutdownOutcome::Unknown => return Err("stop_unknown"),
        BoundShutdownOutcome::Rejected => return Err("management_rejected"),
        BoundShutdownOutcome::NotSent(_) => return Err(FAIL),
    }
    let mut wait = INITIAL_LOCK_BACKOFF;
    let mut lock = loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= end {
            return Err("stop_unknown");
        }
        match HeldExistingLock::try_lock_exclusive(&site.paths.lock_file, &t.pins.daemon_lock) {
            Ok(lock) => break lock,
            Err(ExistingLockError::Busy) => {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(MAX_LOCK_BACKOFF)
            }
            _ => return Err("stop_unknown"),
        }
    };
    require(
        lock.read_diagnostic()
            .is_ok_and(|d| d.instance_id == t.expected_instance),
    )?;
    let ShutdownReceiptCheck::Clean { key, sha256 } =
        inspect_shutdown_receipt(&site.paths, t.expected_instance)
    else {
        return Err("stop_unknown");
    };
    let h = Parked {
        version: 2,
        objects,
        shutdown_key: key,
        shutdown_sha256: sha256,
        delivery: evidence,
    };
    h.check(&site, &s, &t)?;
    require(Evidence::sample(&site, &t, end).await? == h.delivery)?;
    r.service = "stopped";
    s.publish_handoff(encode(&h)?, end.into_std(), |current| {
        lock.verify_unchanged()
            && !cancel.load(Ordering::Acquire)
            && h.check(&site, current, &t).is_ok()
            && h.delivery.current(&t)
    })
    .map_err(|_| "handoff_unknown")?;
    r.result = "parked";
    r.reason = "verified";
    r.service = "parked";
    r.next = "resume";
    Ok(())
}

fn reader_set(t: &Roster, e: &Evidence) -> R<ReaderSet> {
    e.validate(t)?;
    let members = e
        .members
        .iter()
        .map(|m| {
            Ok(ReaderMember {
                principal_id: m.principal_id,
                credential_id: m.selector,
                delivery_binding: t.binding(m.principal_id)?,
            })
        })
        .collect::<R<Vec<_>>>()?;
    Ok(ReaderSet {
        project_id: t.project_id,
        workspace_id: t.workspace_id,
        members,
    })
}
async fn query(
    ctrl: &OverviewControl,
    t: &Roster,
    set: ReaderSet,
    end: Instant,
) -> R<ReaderSetFacts> {
    let id = Uuid::new_v4();
    BoundReaders::from_overview(ctrl)
        .map_err(|_| BAD)?
        .query(id, proof(ctrl, t, id)?, set, end)
        .await
        .map_err(|error| match error {
            OverviewFatalReason::Unsupported => "unsupported_backend",
            _ => FAIL,
        })
}
fn rows(e: &Evidence, f: &ReaderSetFacts) -> Vec<Row> {
    e.members
        .iter()
        .zip(&f.members)
        .map(|(m, f)| {
            let facts = &f.facts;
            let authorization = match facts.status {
                DailyReaderStatus::Active => "active",
                DailyReaderStatus::Expired => "expired",
                DailyReaderStatus::Blocked
                    if facts.reasons.iter().any(|r| r == "reader_revoked") =>
                {
                    "revoked"
                }
                _ => "blocked",
            };
            let next = if !m.matched {
                "inspect"
            } else if authorization == "active" {
                "use"
            } else if facts.reissue_eligible {
                "reissue"
            } else {
                "inspect"
            };
            Row {
                client: m.client,
                authorization,
                remaining_ms: facts.remaining_ms_at_sample,
                delivery: if m.matched { "matched" } else { "drift" },
                next,
            }
        })
        .collect()
}
async fn observe(
    ctrl: &OverviewControl,
    t: &Roster,
    e: &Evidence,
    r: &mut Report,
    end: Instant,
) -> R<()> {
    let f = query(ctrl, t, reader_set(t, e)?, end).await?;
    r.members = rows(e, &f);
    r.service = "running";
    if !f.admitted {
        return Err("reader_not_ready");
    }
    r.result = "observed";
    r.reason = "verified";
    r.next = "use";
    if r.members.iter().any(|m| m.next != "use") {
        return Err("partial");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_is_unique_explicit_and_action_specific() {
        for args in [
            &[
                b"daily".as_slice(),
                b"add",
                b"--client",
                b"codex",
                b"--client",
                b"antigravity",
            ][..],
            &[b"daily", b"remove", b"--confirm"],
            &[b"daily", b"resume", b"--client", b"codex", b"--confirm"],
            &[b"daily", b"reissue", b"--client", b"other", b"--confirm"],
            &[
                b"daily",
                b"add",
                b"--confirm",
                b"--confirm",
                b"--client",
                b"codex",
            ],
        ] {
            assert!(Command::parse(args).is_err());
        }
        let preview = Command::parse(&[b"daily", b"add", b"--client", b"antigravity"]).unwrap();
        assert!(!preview.confirm && preview.client == Some(Client::Antigravity));
        assert!(
            Command::parse(&[
                b"--json",
                b"daily",
                b"resume",
                b"--client",
                b"codex",
                b"--reissue",
                b"--confirm"
            ])
            .unwrap()
            .reissue
        );
    }
    #[test]
    fn roster_never_aliases_identity_or_accepts_an_unknown_client() {
        let a = Member {
            client: Client::Codex,
            principal_id: Uuid::new_v4(),
        };
        let b = Member {
            client: Client::Antigravity,
            principal_id: Uuid::new_v4(),
        };
        assert!(valid_members(&[a, b]));
        for bad in [
            vec![],
            vec![a, a],
            vec![b, a],
            vec![a, b, b],
            vec![
                a,
                Member {
                    principal_id: a.principal_id,
                    ..b
                },
            ],
            vec![Member {
                client: Client::Unknown,
                ..a
            }],
            vec![Member {
                principal_id: Uuid::nil(),
                ..b
            }],
        ] {
            assert!(!valid_members(&bad));
        }
    }

    #[test]
    fn local_v2_round_trip_requires_strict_identity_and_v1_refuses_it() {
        let root = env::temp_dir();
        let key = if cfg!(windows) {
            "1:00000000000000000000000000000001"
        } else {
            "1:1"
        };
        let pins = Pins {
            app_base: key.into(),
            profile_dir: key.into(),
            data: key.into(),
            runtime_base: key.into(),
            runtime_dir: key.into(),
            daemon_lock: key.into(),
            workspace: key.into(),
        };
        let t = Roster {
            version: 2,
            data_dir: root.join("d").to_str().unwrap().into(),
            runtime_dir: root.join("r").to_str().unwrap().into(),
            workspace_root: root.join("w").to_str().unwrap().into(),
            backend: OverviewBackend::File,
            expected_instance: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            pins,
            members: vec![
                Member {
                    client: Client::Codex,
                    principal_id: Uuid::new_v4(),
                },
                Member {
                    client: Client::Antigravity,
                    principal_id: Uuid::new_v4(),
                },
            ],
        };
        let raw = encode(&t).unwrap();
        assert!(Profile::parse(&raw).is_err());
        assert!(Roster::parse(&raw).is_ok_and(|v| v == t));
        assert!(matches!(t.selected(None), Err(INVALID)));
        let duplicate = [br#"{"version":2,"#.as_slice(), &raw[1..]].concat();
        assert!(Roster::parse(&duplicate).is_err());
        let mut with_extra = serde_json::to_value(&t).unwrap();
        with_extra["members"][0]["selector"] = serde_json::json!(Uuid::new_v4());
        assert!(Roster::parse(&encode(&with_extra).unwrap()).is_err());
        let mut invalid = t;
        invalid.expected_instance = Uuid::nil();
        assert!(Roster::parse(&encode(&invalid).unwrap()).is_err());
    }
    #[test]
    fn local_drift_never_becomes_new_delivery_evidence() {
        let entry = Installed {
            client: Client::Codex,
            principal_id: Uuid::new_v4(),
            selector: Uuid::new_v4(),
            slot_key: "slot".into(),
            digest: "record".into(),
            matched: true,
        };
        let before = Evidence {
            receipt_key: "receipt".into(),
            receipt_sha256: "outer".into(),
            members: vec![entry],
        };
        let mut drift = before.clone();
        drift.members[0].matched = false;
        assert!(before.baseline(&drift));
        drift.members[0].slot_key.push('x');
        assert!(!before.baseline(&drift));
        drift = before.clone();
        drift.receipt_key.push('x');
        assert!(!before.baseline(&drift));
    }
}
