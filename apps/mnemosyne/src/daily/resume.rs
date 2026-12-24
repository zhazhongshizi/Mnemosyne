//! Single-use restart of a verified, normally parked synthetic reader,
//! plus offline pre-promotion precheck, reissue, and v13->v14 upgrade coordination.
use super::super::Outcome;
use super::*;
use mnemosyne_daemon::{
    ResumeAdmission, RunningDaemon,
    reissue::{PREVIOUS_DAEMON_SCHEMA_VERSION, ReaderTarget},
};
use mnemosyne_platform::{
    endpoint::{publication_is_live, read_endpoint_checked},
    lock::ResumeLock,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION,
    daily_reader::{DailyReaderCredentialKind, DailyReaderStatus, ReissueDbState},
    identity::{CredentialId, PrincipalId, ProjectId, WorkspaceId},
    overview::encode_workspace_proof_input,
};
use std::io::{IsTerminal, Read};
#[path = "reconcile.rs"]
pub(in crate::daily) mod reconcile;
#[path = "shared.rs"]
pub(in crate::daily) mod shared;
type R<T> = Result<T, &'static str>;
const BAD: &str = "binding_changed";
const FAIL: &str = "unavailable";
const CONFIG: &str = "delivery_changed";
const TOTAL: Duration = Duration::from_secs(15);
const REISSUE_RESUME_TOTAL: Duration = Duration::from_secs(25);
fn require(ok: bool) -> R<()> {
    ok.then_some(()).ok_or(BAD)
}
fn live(end: Instant) -> R<()> {
    before(Instant::now(), end)
}
fn before(now: Instant, end: Instant) -> R<()> {
    (now < end).then_some(()).ok_or(FAIL)
}
fn reserve(now: Instant, end: Instant) -> bool {
    end.saturating_duration_since(now) >= Duration::from_secs(1)
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    version: u8,
    attempt: Uuid,
    previous: Uuid,
    candidate: Uuid,
    profile_key: String,
    profile_sha256: String,
    next_profile_sha256: String,
    handoff_key: String,
    handoff_sha256: String,
    database_key: String,
    config_lock_key: String,
    delivery_sha256: String,
    old_auth_key: String,
    agent_slot_key: String,
}
fn encode<T: Serialize>(v: &T) -> R<Vec<u8>> {
    serde_json::to_vec(v).map_err(|_| FAIL)
}
fn profile(s: &Store) -> R<Profile> {
    let t = Profile::parse(s.bytes().ok_or("not_parked")?).map_err(|_| BAD)?;
    if t.target.backend != OverviewBackend::File {
        return Err("unsupported_backend");
    }
    require(s.identities() == Some((&t.pins.app_base, &t.pins.profile_dir)))?;
    Ok(t)
}
fn next(s: &Store, b: Uuid) -> R<Vec<u8>> {
    let mut t = profile(s)?;
    t.target.expected_instance = b;
    let bytes = encode(&t)?;
    let test = Profile::parse(&bytes).map_err(|_| BAD)?;
    require(test.target == t.target && test.pins == t.pins && test.client == t.client)?;
    Ok(bytes)
}
fn active_handoff(s: &Store, allow_upgrade: bool) -> Option<(&str, &[u8], bool)> {
    if let (Some(k), Some(b)) = (s.handoff_key(), s.handoff_bytes()) {
        Some((k, b, false))
    } else if allow_upgrade
        && let (Some(k), Some(b)) = (s.upgrade_handoff_key(), s.upgrade_handoff_bytes())
    {
        Some((k, b, true))
    } else {
        None
    }
}
impl Pending {
    fn parse_with_upgrade(s: &Store, allow_upgrade: bool) -> R<Self> {
        let (_, raw) = s.pending().ok_or(BAD)?;
        let p: Self = serde_json::from_slice(raw).map_err(|_| BAD)?;
        require(
            p.version == 1
                && raw == encode(&p)?
                && ![p.attempt, p.previous, p.candidate]
                    .iter()
                    .any(Uuid::is_nil)
                && p.previous != p.candidate
                && [
                    &p.profile_key,
                    &p.handoff_key,
                    &p.database_key,
                    &p.config_lock_key,
                    &p.old_auth_key,
                    &p.agent_slot_key,
                ]
                .iter()
                .all(|k| Pins::valid_key(k))
                && [
                    &p.profile_sha256,
                    &p.next_profile_sha256,
                    &p.handoff_sha256,
                    &p.delivery_sha256,
                ]
                .iter()
                .all(|k| is_lowercase_hex_64(k)),
        )?;
        let t = profile(s)?;
        require(sha256_lower_hex(&next(s, p.candidate)?) == p.next_profile_sha256)?;
        let handoff = active_handoff(s, allow_upgrade);
        if t.target.expected_instance == p.previous {
            require(
                s.profile_key() == Some(&p.profile_key)
                    && s.profile_sha256() == Some(p.profile_sha256.clone())
                    && handoff.is_some(),
            )?;
        } else {
            require(
                t.target.expected_instance == p.candidate
                    && s.profile_sha256() == Some(p.next_profile_sha256.clone()),
            )?
        }
        if let Some((hk, raw, _)) = handoff {
            let h = Handoff::parse(raw).map_err(|_| BAD)?;
            require(
                hk == p.handoff_key
                    && sha256_lower_hex(raw) == p.handoff_sha256
                    && h.profile_key == p.profile_key
                    && h.profile_sha256 == p.profile_sha256
                    && h.database_key == p.database_key
                    && h.config_lock_key == p.config_lock_key
                    && h.delivery_sha256 == p.delivery_sha256,
            )?;
        }
        Ok(p)
    }
}

pub(super) struct Site {
    pub(super) t: Profile,
    pub(super) paths: ResolvedPaths,
    pub(super) w: PathBuf,
    pub(super) r: PathBuf,
    pub(super) c: fs::File,
    pub(super) ck: String,
}
impl Site {
    pub(super) fn open(s: &Store) -> R<Self> {
        let t = profile(s)?;
        Self::with_target(s, t)
    }
    fn with_target(s: &Store, t: Profile) -> R<Self> {
        let (data, _) =
            verify_non_git_private_dir(Path::new(&t.target.data_dir)).map_err(|_| BAD)?;
        let (r, _) =
            verify_non_git_private_dir(Path::new(&t.target.runtime_dir)).map_err(|_| BAD)?;
        let (w, _) = verify_workspace_dir(Path::new(&t.target.workspace_root)).map_err(|_| BAD)?;
        let paths = existing_explicit_paths(&data, &r).map_err(|_| BAD)?;
        let (c, ck) = open_existing_config_lock_with_key(&data).map_err(|_| CONFIG)?;
        let site = Self {
            t,
            paths,
            w,
            r,
            c,
            ck,
        };
        site.pins(s)?;
        Ok(site)
    }
    pub(super) fn pins(&self, s: &Store) -> R<()> {
        let p = &self.t.pins;
        let d = &self.paths.data_dir;
        let targets = [
            (d.as_path(), p.data.as_str()),
            (&self.r, &p.runtime_base),
            (&self.w, &p.workspace),
        ];
        s.separated(targets).map_err(|_| BAD)?;
        for (path, key) in targets {
            require(managed_key(path, true).ok().as_deref() == Some(key))?
        }
        require(
            ![d, &self.r].iter().any(|dir| {
                self.w.starts_with(dir)
                    || dir.starts_with(&self.w)
                    || dir.ancestors().any(|a| !is_not_found(&a.join(".git")))
            }) && managed_key(&self.paths.runtime_dir, true).ok().as_ref() == Some(&p.runtime_dir)
                && managed_key(&self.paths.lock_file, false).ok().as_ref() == Some(&p.daemon_lock)
                && verify_held_config_lock(&self.c, d, &self.ck),
        )?;
        for dir in [d, &self.r, &self.paths.runtime_dir] {
            verify_private_dir(dir).map_err(|_| BAD)?
        }
        Ok(())
    }
    pub(super) async fn git(&self, end: Instant) -> R<()> {
        live(end)?;
        verify_readonly_installed_git_before(&self.w, &self.t.pins.workspace, self.t.client, end)
            .await
            .map_err(|_| CONFIG)?;
        live(end)
    }
    fn delivery(&self) -> R<(HeldDeliverySnapshot, Uuid, String)> {
        let d = &self.paths.data_dir;
        let delivery = verify_held_delivery_strict(
            &self.c,
            &self.ck,
            d,
            &self.w,
            &self.t.pins.workspace,
            &self.t,
        )
        .ok_or(CONFIG)?;
        let id = crate::workspace_config::installed_reader(&self.w, d, &self.r, self.t.client)
            .ok_or(CONFIG)?;
        let dir = d.join("agent-credentials");
        verify_private_dir(&dir).map_err(|_| CONFIG)?;
        let key = inspect_private_single_link_key(&dir.join(format!("{id}.token")))
            .map_err(|_| CONFIG)?;
        Ok((delivery, id, key))
    }
    pub(super) fn delivery_binding(&self) -> R<String> {
        crate::workspace_config::compute_reader_delivery_binding(
            self.t.target.project_id,
            self.t.target.workspace_id,
            self.t.target.principal_id,
            &self.t.pins.workspace,
        )
        .ok_or(BAD)
    }
    fn inspect(&self, s: &Store, running: bool) -> R<(String, String, Uuid, String, String)> {
        self.pins(s)?;
        let paths = &self.paths;
        audit_data_dir(
            &paths.data_dir,
            &expected_role_file_name(self.t.target.principal_id),
            running,
        )
        .map_err(|_| BAD)?;
        let db = inspect_existing_database_key(&paths.data_dir, &paths.db_file).map_err(|_| BAD)?;
        let auth = inspect_private_single_link_key(&paths.secret_file).map_err(|_| BAD)?;
        let (snap, id, slot) = self.delivery()?;
        Ok((db, auth, id, slot, snap.delivery_sha256))
    }
    pub(super) fn db_schema_version(&self) -> R<u32> {
        let mut header = [0; 100];
        fs::File::open(&self.paths.db_file)
            .and_then(|mut f| f.read_exact(&mut header))
            .map_err(|_| BAD)?;
        require(
            &header[..16] == b"SQLite format 3\0"
                && header[18..20] == [2, 2]
                && &header[68..72] == b"MNEM",
        )?;
        Ok(u32::from_be_bytes([
            header[60], header[61], header[62], header[63],
        ]))
    }
    pub(super) fn stopped_with_options(
        &self,
        s: &Store,
        allow_upgrade_handoff: bool,
        allow_v13_header: bool,
    ) -> R<(Handoff, Uuid, String, String)> {
        s.verify_daily_state().map_err(|_| BAD)?;
        let a = self.t.target.expected_instance;

        let (_, raw, _) = active_handoff(s, allow_upgrade_handoff).ok_or("not_parked")?;
        let h = Handoff::parse(raw).map_err(|_| BAD)?;
        let (database_key, old_auth_key, id, agent_slot_key, delivery_sha256) =
            self.inspect(s, false)?;
        require(
            s.profile_key() == Some(&h.profile_key)
                && s.profile_sha256() == Some(h.profile_sha256.clone())
                && database_key == h.database_key
                && is_not_found(&self.paths.endpoint_file),
        )?;
        audit_runtime_dir_stopped(&self.paths, None).map_err(|_| BAD)?;
        require(
            matches!(inspect_shutdown_receipt(&self.paths,a),ShutdownReceiptCheck::Clean{key,sha256} if key==h.shutdown_key&&sha256==h.shutdown_sha256),
        )?;
        if h.config_lock_key != self.ck || h.delivery_sha256 != delivery_sha256 {
            return Err(CONFIG);
        }
        let ver = self.db_schema_version()?;
        if ver == 13 && !allow_v13_header {
            return Err("upgrade_required");
        }
        require(ver == 14 || (allow_v13_header && ver == 13))?;
        Ok((h, id, old_auth_key, agent_slot_key))
    }
    fn offline(
        &self,
        s: &Store,
        attempt: Uuid,
        b: Uuid,
        allow_upgrade_handoff: bool,
    ) -> R<(Pending, Uuid)> {
        self.offline_with_v13(s, attempt, b, allow_upgrade_handoff, false)
    }
    pub(super) fn offline_with_v13(
        &self,
        s: &Store,
        attempt: Uuid,
        b: Uuid,
        allow_upgrade_handoff: bool,
        allow_v13_header: bool,
    ) -> R<(Pending, Uuid)> {
        let a = self.t.target.expected_instance;
        require(a != b && !b.is_nil() && !attempt.is_nil())?;
        let (h, id, old_auth_key, agent_slot_key) =
            self.stopped_with_options(s, allow_upgrade_handoff, allow_v13_header)?;
        let (hk, raw, _) = active_handoff(s, allow_upgrade_handoff).ok_or(BAD)?;
        Ok((
            Pending {
                version: 1,
                attempt,
                previous: a,
                candidate: b,
                profile_key: h.profile_key,
                profile_sha256: h.profile_sha256,
                next_profile_sha256: sha256_lower_hex(&next(s, b)?),
                handoff_key: hk.into(),
                handoff_sha256: sha256_lower_hex(raw),
                database_key: h.database_key,
                config_lock_key: self.ck.clone(),
                delivery_sha256: h.delivery_sha256,
                old_auth_key,
                agent_slot_key,
            },
            id,
        ))
    }
    fn current(&self, s: &Store, p: &Pending) -> R<Uuid> {
        let (db, _, id, slot, delivery) = self.inspect(s, true)?;
        require(
            db == p.database_key
                && slot == p.agent_slot_key
                && delivery == p.delivery_sha256
                && self.ck == p.config_lock_key,
        )?;
        Ok(id)
    }
    fn published(&self, s: &Store, p: &Pending) -> R<String> {
        s.verify_daily_state().map_err(|_| BAD)?;
        self.current(s, p)?;
        let key = inspect_private_single_link_key(&self.paths.secret_file).map_err(|_| BAD)?;
        audit_runtime_dir_running(&self.paths, p.candidate).map_err(|_| BAD)?;
        let ep = read_endpoint_checked(&self.paths).map_err(|_| BAD)?;
        require(
            key != p.old_auth_key
                && ep.credential_backend
                    == mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile
                && !ep.credential_revoked
                && ep.instance_id == p.candidate
                && ep.credential_generation == 1
                && publication_is_live(&self.paths, &ep),
        )?;
        Ok(key)
    }
    async fn observe(&self, s: &Store, p: &Pending, end: Instant) -> R<OverviewControl> {
        let pin = mnemosyne_platform::endpoint::PublicationPin::capture(
            &self.paths,
            &read_endpoint_checked(&self.paths).map_err(|_| BAD)?,
        )
        .ok_or(BAD)?;
        let auth = self.published(s, p)?;
        self.git(end).await?;
        let mut query = self.t.target.clone();
        query.expected_instance = p.candidate;
        let x = &self.t.pins;
        let mut ctrl = OverviewControl::open_binding_before(
            &query,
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
        require(auth == self.published(s, p)?)?;
        let (snap, selector, _) = self.delivery()?;
        if ctrl.control_protocol_version() == CONTROL_PROTOCOL_VERSION {
            let req_id = Uuid::new_v4();
            let proof_in = encode_workspace_proof_input(
                req_id,
                query.project_id,
                query.workspace_id,
                ctrl.workspace_canonical_path(),
                ctrl.workspace_object_key(),
            )
            .ok_or(BAD)?;
            let facts = ctrl
                .daily_reader(
                    req_id,
                    query.project_id,
                    query.workspace_id,
                    query.principal_id,
                    selector,
                    sha256_lower_hex(&proof_in),
                    self.delivery_binding()?,
                    end,
                )
                .await
                .map_err(|_| FAIL)?;
            if facts.status != DailyReaderStatus::Active
                || snap.local.client != self.t.client
                || snap.local.role != OverviewRoleKind::Read
                || snap.local.files != OverviewFilesState::Matched
            {
                return Err("reader_not_ready");
            }
        } else {
            let server = overview::observe_server(&query, &ctrl, end)
                .await
                .map_err(|_| FAIL)?;
            let report =
                OverviewCliReport::from_observations(server, Some(snap.local)).map_err(|_| FAIL)?;
            qualify(report, Some(self.t.client), "existing").map_err(|_| "reader_not_ready")?;
        }
        ctrl.verify_unchanged().map_err(|_| BAD)?;
        require(auth == self.published(s, p)?)?;
        live(end)?;
        Ok(ctrl)
    }
}
pub(in crate::daily) async fn pending_status(s: &Store, end: Instant) -> Outcome {
    let invalid = Outcome::error(1, "unknown", "resume_record_invalid");
    let Ok(p) = Pending::parse_with_upgrade(s, true) else {
        return invalid;
    };
    let Ok(site) = Site::open(s) else {
        return invalid;
    };
    if site.c.try_lock().is_err() || site.observe(s, &p, end).await.is_err() {
        return Outcome::error(1, "unknown", "resume_pending_unknown");
    }
    Outcome::error(3, "unknown", "resume_pending_observed")
}

// The private channel is directional. A reader consumes exactly one bounded
// message at a time, never waits for the long-lived daemon to close stdout.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) enum Frame {
    SharedArm {
        b: Uuid,
        challenge: Uuid,
        millis: u64,
        attempt: Uuid,
        key: String,
        hash: String,
    },
    SharedMaintenance {
        b: Uuid,
        challenge: Uuid,
        millis: u64,
        client: OverviewClientKind,
        operation_id: Uuid,
        reconcile: bool,
    },
    SharedPrepared {
        b: Uuid,
        attempt: Uuid,
        selectors: Vec<Uuid>,
    },
    Hello {
        b: Uuid,
        challenge: Uuid,
    },
    Arm {
        b: Uuid,
        challenge: Uuid,
        attempt: Uuid,
        key: String,
        hash: String,
        millis: u64,
    },
    ArmUpgrade {
        b: Uuid,
        challenge: Uuid,
        attempt: Uuid,
        key: String,
        hash: String,
        millis: u64,
    },
    PrecheckFailed {
        b: Uuid,
        attempt: Uuid,
        reason: String,
    },
    Prepared {
        b: Uuid,
        attempt: Uuid,
    },
    Activate {
        b: Uuid,
        attempt: Uuid,
    },
    Active {
        b: Uuid,
        attempt: Uuid,
    },
    UpgradeV13 {
        b: Uuid,
        challenge: Uuid,
        millis: u64,
    },
    Upgraded {
        b: Uuid,
        skip_reissue: bool,
    },
    ReissuePrepare {
        b: Uuid,
        challenge: Uuid,
        operation_id: Uuid,
        allow_previous_control: bool,
        millis: u64,
    },
    ReissuePrepared {
        b: Uuid,
        operation_id: Uuid,
        new_credential_id: Uuid,
        auth_version: i64,
        approved_ttl_seconds: u32,
    },
    ReissueCommit {
        b: Uuid,
        operation_id: Uuid,
        new_credential_id: Uuid,
        pending_key: String,
        pending_sha256: String,
    },
    ReissueCommitted {
        b: Uuid,
        operation_id: Uuid,
        new_credential_id: Uuid,
        expires_at_ms: i64,
    },
    ReconcileReissue {
        b: Uuid,
        challenge: Uuid,
        cleanup_uncommitted: bool,
        millis: u64,
    },
    ReissueStatus {
        b: Uuid,
        state: ReissueDbState,
        auth_version: Option<i64>,
        approved_ttl_seconds: Option<u32>,
        new_status: Option<DailyReaderStatus>,
        old_revoked: Option<bool>,
    },
}
fn packet(frame: &Frame) -> R<Vec<u8>> {
    let body = encode(&(1u8, frame))?;
    require(body.len() <= 1024)?;
    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
    bytes.extend(body);
    Ok(bytes)
}
fn receive(input: &mut impl Read) -> R<Frame> {
    let mut size = [0; 4];
    input.read_exact(&mut size).map_err(|_| FAIL)?;
    let n = u32::from_be_bytes(size) as usize;
    require((1..=1024).contains(&n))?;
    let mut buf = vec![0; n];
    input.read_exact(&mut buf).map_err(|_| FAIL)?;
    let (v, f): (u8, Frame) = serde_json::from_slice(&buf).map_err(|_| FAIL)?;
    require(v == 1 && packet(&f)?[4..] == buf)?;
    Ok(f)
}
pub(super) async fn recv_frame<T: Read + Send + 'static>(
    mut input: T,
    end: Instant,
) -> R<(T, Frame)> {
    live(end)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let result = receive(&mut input);
            let _ = tx.send((input, result));
        })
        .map_err(|_| FAIL)?;
    let (input, f) = tokio::time::timeout_at(end, rx)
        .await
        .map_err(|_| FAIL)?
        .map_err(|_| FAIL)?;
    live(end)?;
    Ok((input, f?))
}
pub(super) fn send_frame(out: &mut impl Write, f: &Frame, end: Instant) -> R<()> {
    let bytes = packet(f)?;
    live(end)?;
    out.write_all(&bytes)
        .and_then(|_| out.flush())
        .map_err(|_| FAIL)
}
fn cutoff(entry: Instant, hello: Instant, millis: u64, now: Instant) -> R<Instant> {
    require((1..=15000).contains(&millis) && hello >= entry && now >= hello)?;
    let end = entry.checked_add(TOTAL).ok_or(FAIL)?.min(
        hello
            .checked_add(Duration::from_millis(millis))
            .ok_or(FAIL)?,
    );
    before(now, end)?;
    Ok(end)
}
fn maintenance_cutoff(entry: Instant, hello: Instant, millis: u64, now: Instant) -> R<Instant> {
    require((1..=25000).contains(&millis) && hello >= entry && now >= hello)?;
    let end = entry.checked_add(REISSUE_RESUME_TOTAL).ok_or(FAIL)?.min(
        hello
            .checked_add(Duration::from_millis(millis))
            .ok_or(FAIL)?,
    );
    before(now, end)?;
    Ok(end)
}
// Only enter the operation after validating the full frame and the local clock.
// Dc remains anchored to the write of HELLO across all later waits.
fn admit_arm<T>(
    entry: Instant,
    hello: Instant,
    millis: u64,
    now: Instant,
    work: impl FnOnce(Instant) -> R<T>,
) -> R<T> {
    let end = cutoff(entry, hello, millis, now)?;
    work(end)
}
fn accept_activation(frame: Frame, b: Uuid, attempt: Uuid, now: Instant, end: Instant) -> R<()> {
    before(now, end)?;
    require(frame == Frame::Activate { b, attempt })
}
fn open_offline(armed: bool, allow_upgrade_handoff: bool) -> R<(Store, Site, ResumeLock)> {
    let mut s = Store::open().map_err(|_| FAIL)?;
    s.load_daily_state().map_err(|_| BAD)?;
    if s.has_conflicting_state() || s.reissue_pending().is_some() {
        return Err("pending");
    }
    if s.pending().is_some() != armed {
        return Err("pending");
    }
    if active_handoff(&s, allow_upgrade_handoff).is_none() {
        if s.upgrade_handoff_bytes().is_some() {
            return Err("upgrade_required");
        }
        return Err("not_parked");
    }
    let site = Site::open(&s)?;
    site.c.try_lock().map_err(|_| "busy")?;
    let lock = ResumeLock::acquire(
        &site.paths.lock_file,
        &site.t.pins.daemon_lock,
        site.t.target.expected_instance,
    )
    .map_err(|e| {
        if e == ExistingLockError::Busy {
            "busy"
        } else {
            BAD
        }
    })?;
    // A competing reconciler may have retired this attempt before we took the locks.
    s.verify_daily_state().map_err(|_| BAD)?;
    Ok((s, site, lock))
}

fn open_offline_for_maintenance() -> R<(Store, Site, ResumeLock)> {
    let mut s = Store::open().map_err(|_| FAIL)?;
    s.load_daily_state().map_err(|_| BAD)?;
    if s.has_conflicting_state() || s.pending().is_some() {
        return Err("pending");
    }
    // Full Site::open verifies profile, pins, separated dirs, private dirs, and config lock key
    // without acquiring workspace-config.lock (which the parent holds exclusively across maintenance).
    let site = Site::open(&s)?;
    let lock = ResumeLock::acquire(
        &site.paths.lock_file,
        &site.t.pins.daemon_lock,
        site.t.target.expected_instance,
    )
    .map_err(|e| {
        if e == ExistingLockError::Busy {
            "busy"
        } else {
            BAD
        }
    })?;
    s.verify_daily_state().map_err(|_| BAD)?;
    Ok((s, site, lock))
}

async fn child(entry: Instant) -> R<()> {
    require(!io::stdin().is_terminal() && !io::stdout().is_terminal())?;
    let b = Uuid::new_v4();
    let challenge = Uuid::new_v4();
    let mut out = io::stdout();
    let bytes = packet(&Frame::Hello { b, challenge })?;
    let initial = entry + REISSUE_RESUME_TOTAL;
    live(initial)?;
    let hello = Instant::now();
    out.write_all(&bytes)
        .and_then(|_| out.flush())
        .map_err(|_| FAIL)?;
    let (input, first) = recv_frame(io::stdin(), initial).await?;

    match first {
        Frame::SharedArm {
            b: candidate,
            challenge: echo,
            millis,
            attempt,
            key,
            hash,
        } => {
            require(echo == challenge && candidate == b && !attempt.is_nil())?;
            let end = cutoff(entry, hello, millis, Instant::now())?;
            shared::child_arm(input, out, b, attempt, key, hash, end).await
        }
        Frame::SharedMaintenance {
            b: candidate,
            challenge: echo,
            millis,
            client,
            operation_id,
            reconcile,
        } => {
            require(echo == challenge && candidate == b && !operation_id.is_nil())?;
            let end = maintenance_cutoff(entry, hello, millis, Instant::now())?;
            shared::maintenance(input, out, b, client, operation_id, reconcile, end).await
        }
        Frame::UpgradeV13 {
            b: candidate,
            challenge: echo,
            millis,
        } => {
            require(echo == challenge && candidate == b)?;
            let end = maintenance_cutoff(entry, hello, millis, Instant::now())?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let signal = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            });
            let (s, site, lock) = open_offline_for_maintenance()?;
            require(s.reissue_pending().is_none() && active_handoff(&s, true).is_some())?;
            site.git(end).await?;
            // Full original stopped evidence verification BEFORE any DB read/write!
            let (h, selector, auth_key, old_slot_key) =
                site.stopped_with_options(&s, true, true)?;
            let binding = site.delivery_binding()?;
            let target = ReaderTarget {
                project_id: ProjectId(site.t.target.project_id),
                workspace_id: WorkspaceId(site.t.target.workspace_id),
                principal_id: PrincipalId(site.t.target.principal_id),
                credential_id: CredentialId(selector),
                delivery_binding: binding,
            };
            let precheck = mnemosyne_daemon::reissue::offline_precheck_resume(
                &site.paths,
                &auth_key,
                site.t.target.expected_instance,
                &target,
                site.w.to_str().ok_or(BAD)?,
                &site.t.pins.workspace,
                true,
                true,
            )
            .map_err(|_| FAIL)?;
            let skip_reissue = if precheck.schema_version == PREVIOUS_DAEMON_SCHEMA_VERSION {
                if !precheck.facts.reissue_eligible {
                    signal.abort();
                    return Err("reader_not_ready");
                }
                let gate_cancel = cancelled.clone();
                let gate_paths = site.paths.clone();
                let gate_db_key = h.database_key.clone();
                let gate_sh_key = h.shutdown_key.clone();
                let gate_sh_sha = h.shutdown_sha256.clone();
                let gate_auth_key = auth_key.clone();
                let gate_slot_path = site
                    .paths
                    .data_dir
                    .join("agent-credentials")
                    .join(format!("{selector}.token"));
                let gate_slot_key = old_slot_key.clone();
                let gate_expected_a = site.t.target.expected_instance;
                let gate_store = Arc::new(s);
                let gate_store_ref = gate_store.clone();
                let res = mnemosyne_daemon::reissue::offline_upgrade_v13_to_v14(
                    &site.paths,
                    &auth_key,
                    site.t.target.expected_instance,
                    move || {
                        !gate_cancel.load(Ordering::Acquire)
                            && Instant::now() < end
                            && gate_store_ref.verify_daily_state().is_ok()
                            && inspect_existing_database_key(
                                &gate_paths.data_dir,
                                &gate_paths.db_file,
                            )
                            .ok()
                            .as_deref()
                                == Some(gate_db_key.as_str())
                            && inspect_private_single_link_key(&gate_paths.secret_file)
                                .ok()
                                .as_deref()
                                == Some(gate_auth_key.as_str())
                            && inspect_private_single_link_key(&gate_slot_path)
                                .ok()
                                .as_deref()
                                == Some(gate_slot_key.as_str())
                            && matches!(
                                inspect_shutdown_receipt(&gate_paths, gate_expected_a),
                                ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                                    if key == &gate_sh_key && sha256 == &gate_sh_sha
                            )
                    },
                )
                .await;
                signal.abort();
                res.map_err(|_| FAIL)?;
                require(gate_store.verify_daily_state().is_ok())?;
                false
            } else {
                signal.abort();
                // Already v14: if an earlier interrupted `--upgrade --reissue` already
                // issued an active scoped_reader covering the resume window, skip duplicate reissue!
                let already_scoped_active = precheck.facts.credential_kind
                    == DailyReaderCredentialKind::ScopedReader
                    && precheck.facts.status == DailyReaderStatus::Active
                    && precheck
                        .facts
                        .remaining_ms_at_sample
                        .is_some_and(|ms| ms > TOTAL.as_millis() as u64);
                if !already_scoped_active && !precheck.facts.reissue_eligible {
                    return Err("reader_not_ready");
                }
                already_scoped_active
            };
            require(lock.verify())?;
            drop(lock);
            send_frame(&mut out, &Frame::Upgraded { b, skip_reissue }, end)?;
            Ok(())
        }
        Frame::ReissuePrepare {
            b: candidate,
            challenge: echo,
            operation_id,
            allow_previous_control,
            millis,
        } => {
            require(echo == challenge && candidate == b && !operation_id.is_nil())?;
            let end = maintenance_cutoff(entry, hello, millis, Instant::now())?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let signal = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            });
            let (s, site, lock) = open_offline_for_maintenance()?;
            require(s.reissue_pending().is_none())?;
            let (hk_orig, h_raw_orig, _) =
                active_handoff(&s, allow_previous_control).ok_or("not_parked")?;
            let hk_orig = hk_orig.to_owned();
            let h_sha_orig = sha256_lower_hex(h_raw_orig);
            site.git(end).await?;
            // Full original stopped evidence verification (pins, db_key, shutdown receipt key+sha,
            // no endpoint/sidecars, delivery_sha256, schema v14) BEFORE opening SQLite!
            let (h, selector, auth_key, old_slot_key) =
                site.stopped_with_options(&s, allow_previous_control, false)?;
            let binding = site.delivery_binding()?;
            let target = ReaderTarget {
                project_id: ProjectId(site.t.target.project_id),
                workspace_id: WorkspaceId(site.t.target.workspace_id),
                principal_id: PrincipalId(site.t.target.principal_id),
                credential_id: CredentialId(selector),
                delivery_binding: binding,
            };
            let prep_cancel = cancelled.clone();
            let (session, new_id, auth_version, approved_ttl_seconds) =
                match mnemosyne_daemon::reissue::OfflineReissueSession::prepare(
                    site.paths.clone(),
                    &auth_key,
                    site.t.target.expected_instance,
                    target,
                    site.w.to_str().ok_or(BAD)?.to_owned(),
                    site.t.pins.workspace.clone(),
                    allow_previous_control,
                    move || !prep_cancel.load(Ordering::Acquire) && Instant::now() < end,
                )
                .await
                {
                    Ok(v) => v,
                    Err(_) => {
                        signal.abort();
                        return Err(FAIL);
                    }
                };
            if send_frame(
                &mut out,
                &Frame::ReissuePrepared {
                    b,
                    operation_id,
                    new_credential_id: new_id.0,
                    auth_version,
                    approved_ttl_seconds,
                },
                end,
            )
            .is_err()
            {
                signal.abort();
                session.abort_and_close().await;
                return Err(FAIL);
            }
            let commit_frame = match recv_frame(input, end).await {
                Ok((_, f)) => f,
                Err(_) => {
                    signal.abort();
                    session.abort_and_close().await;
                    return Err(FAIL);
                }
            };
            let Frame::ReissueCommit {
                b: cb,
                operation_id: cop,
                new_credential_id: cnew,
                pending_key,
                pending_sha256,
            } = commit_frame
            else {
                signal.abort();
                session.abort_and_close().await;
                return Err(BAD);
            };
            // Strictly verify the published `reissue-pending-v1.json` AND re-verify all original
            // stopped evidence BEFORE allowing any v12 incomplete, slot write, or DB commit!
            let expected_mode = if allow_previous_control {
                super::reissue::ReissueMode::Upgrade
            } else {
                super::reissue::ReissueMode::Offline
            };
            let mut s2 = match Store::open() {
                Ok(st) => st,
                Err(_) => {
                    signal.abort();
                    session.abort_and_close().await;
                    return Err(BAD);
                }
            };
            let intent_valid = cb == b
                && cop == operation_id
                && cnew == new_id.0
                && lock.verify()
                && !cancelled.load(Ordering::Acquire)
                && Instant::now() < end
                && s2.load_daily_state().is_ok()
                && !s2.has_conflicting_state()
                && s2.pending().is_none()
                && s2.reissue_pending().is_some_and(|(k, raw)| {
                    k == pending_key && sha256_lower_hex(raw) == pending_sha256
                })
                && super::reissue::ReissuePending::parse(&s2).is_ok_and(|p| {
                    p.mode == expected_mode
                        && p.operation_id == operation_id
                        && p.instance_id == site.t.target.expected_instance
                        && p.profile_key == h.profile_key
                        && p.profile_sha256 == h.profile_sha256
                        && p.handoff_key.as_deref() == Some(hk_orig.as_str())
                        && p.handoff_sha256.as_deref() == Some(h_sha_orig.as_str())
                        && p.database_key == h.database_key
                        && p.config_lock_key == h.config_lock_key
                        && p.old_delivery_sha256 == h.delivery_sha256
                        && p.old_credential_id == selector
                        && p.old_slot_key == old_slot_key
                        && p.new_credential_id == new_id.0
                        && p.auth_version == auth_version
                        && p.approved_ttl_seconds == approved_ttl_seconds
                })
                && site.pins(&s2).is_ok()
                && inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
                    .ok()
                    .as_deref()
                    == Some(h.database_key.as_str())
                && inspect_private_single_link_key(&site.paths.secret_file)
                    .ok()
                    .as_deref()
                    == Some(auth_key.as_str())
                && inspect_private_single_link_key(
                    &site
                        .paths
                        .data_dir
                        .join("agent-credentials")
                        .join(format!("{selector}.token")),
                )
                .ok()
                .as_deref()
                    == Some(old_slot_key.as_str())
                && matches!(
                    inspect_shutdown_receipt(&site.paths, site.t.target.expected_instance),
                    ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                        if key == &h.shutdown_key && sha256 == &h.shutdown_sha256
                );
            if !intent_valid {
                signal.abort();
                session.abort_and_close().await;
                return Err(BAD);
            }
            let gate_store = Arc::new(s2);
            let gate_store_ref = gate_store.clone();
            let gate_cancel = cancelled.clone();
            let gate_paths = site.paths.clone();
            let gate_db_key = h.database_key.clone();
            let gate_sh_key = h.shutdown_key.clone();
            let gate_sh_sha = h.shutdown_sha256.clone();
            let gate_auth_key = auth_key.clone();
            let gate_slot_path = site
                .paths
                .data_dir
                .join("agent-credentials")
                .join(format!("{selector}.token"));
            let gate_slot_key = old_slot_key.clone();
            let gate_expected_a = site.t.target.expected_instance;
            let committed = session
                .commit_and_close(operation_id, move || {
                    !gate_cancel.load(Ordering::Acquire)
                        && Instant::now() < end
                        && gate_store_ref.verify_daily_state().is_ok()
                        && inspect_existing_database_key(&gate_paths.data_dir, &gate_paths.db_file)
                            .ok()
                            .as_deref()
                            == Some(gate_db_key.as_str())
                        && inspect_private_single_link_key(&gate_paths.secret_file)
                            .ok()
                            .as_deref()
                            == Some(gate_auth_key.as_str())
                        && inspect_private_single_link_key(&gate_slot_path)
                            .ok()
                            .as_deref()
                            == Some(gate_slot_key.as_str())
                        && matches!(
                            inspect_shutdown_receipt(&gate_paths, gate_expected_a),
                            ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                                if key == &gate_sh_key && sha256 == &gate_sh_sha
                        )
                })
                .await;
            signal.abort();
            let committed = committed.map_err(|_| FAIL)?;
            require(lock.verify() && gate_store.verify_daily_state().is_ok())?;
            drop(lock);
            send_frame(
                &mut out,
                &Frame::ReissueCommitted {
                    b,
                    operation_id,
                    new_credential_id: new_id.0,
                    expires_at_ms: committed.expires_at_ms,
                },
                end,
            )?;
            Ok(())
        }
        Frame::ReconcileReissue {
            b: candidate,
            challenge: echo,
            cleanup_uncommitted,
            millis,
        } => {
            require(echo == challenge && candidate == b)?;
            let end = maintenance_cutoff(entry, hello, millis, Instant::now())?;
            let (s, site, lock) = open_offline_for_maintenance()?;
            let pending = super::reissue::ReissuePending::parse(&s)?;
            require(pending.mode != super::reissue::ReissueMode::Online)?;
            let allow_prev = pending.mode == super::reissue::ReissueMode::Upgrade;
            let (hk, h_raw, _) = active_handoff(&s, allow_prev).ok_or(BAD)?;
            let h = Handoff::parse(h_raw).map_err(|_| BAD)?;
            let h_sha = sha256_lower_hex(h_raw);
            // Full original stopped evidence verification BEFORE opening SQLite!
            require(
                pending.instance_id == site.t.target.expected_instance
                    && s.profile_key() == Some(&pending.profile_key)
                    && s.profile_sha256() == Some(pending.profile_sha256.clone())
                    && h.profile_key == pending.profile_key
                    && h.profile_sha256 == pending.profile_sha256
                    && h.database_key == pending.database_key
                    && h.config_lock_key == pending.config_lock_key
                    && site.ck == pending.config_lock_key
                    && is_not_found(&site.paths.endpoint_file)
                    && site.db_schema_version()? == 14,
            )?;
            let exact_orig_handoff = pending.handoff_key.as_deref() == Some(hk)
                && pending.handoff_sha256.as_deref() == Some(h_sha.as_str())
                && h.delivery_sha256 == pending.old_delivery_sha256;
            // CleanupUncommitted requires the exact original un-updated handoff; read-only
            // Status also permits a post-handoff-update handoff whose shutdown/db/profile keys match.
            require(exact_orig_handoff || !cleanup_uncommitted)?;
            audit_data_dir(
                &site.paths.data_dir,
                &expected_role_file_name(site.t.target.principal_id),
                false,
            )
            .map_err(|_| BAD)?;
            let db_key = inspect_existing_database_key(&site.paths.data_dir, &site.paths.db_file)
                .map_err(|_| BAD)?;
            require(db_key == pending.database_key)?;
            audit_runtime_dir_stopped(&site.paths, None).map_err(|_| BAD)?;
            require(matches!(
                inspect_shutdown_receipt(&site.paths, site.t.target.expected_instance),
                ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                    if key == &h.shutdown_key && sha256 == &h.shutdown_sha256
            ))?;
            let auth_key =
                inspect_private_single_link_key(&site.paths.secret_file).map_err(|_| BAD)?;
            let binding = site.delivery_binding()?;
            let target = ReaderTarget {
                project_id: ProjectId(site.t.target.project_id),
                workspace_id: WorkspaceId(site.t.target.workspace_id),
                principal_id: PrincipalId(site.t.target.principal_id),
                credential_id: CredentialId(pending.old_credential_id),
                delivery_binding: binding,
            };
            let (state, auth_version, approved_ttl_seconds, new_status, old_revoked) =
                if cleanup_uncommitted {
                    let st = mnemosyne_daemon::reissue::offline_reconcile_cleanup_uncommitted(
                        &site.paths,
                        &auth_key,
                        site.t.target.expected_instance,
                        pending.operation_id,
                        target,
                        CredentialId(pending.new_credential_id),
                        site.w.to_str().ok_or(BAD)?,
                        &site.t.pins.workspace,
                        allow_prev,
                    )
                    .await
                    .map_err(|_| FAIL)?;
                    (st, None, None, None, None)
                } else {
                    let info = mnemosyne_daemon::reissue::offline_reconcile_reissue_status(
                        &site.paths,
                        &auth_key,
                        site.t.target.expected_instance,
                        pending.operation_id,
                        target,
                        CredentialId(pending.new_credential_id),
                        site.w.to_str().ok_or(BAD)?,
                        &site.t.pins.workspace,
                        allow_prev,
                    )
                    .await
                    .map_err(|_| FAIL)?;
                    (
                        info.state,
                        info.auth_version,
                        info.approved_ttl_seconds,
                        info.new_status,
                        info.old_revoked,
                    )
                };
            require(lock.verify())?;
            drop(lock);
            send_frame(
                &mut out,
                &Frame::ReissueStatus {
                    b,
                    state,
                    auth_version,
                    approved_ttl_seconds,
                    new_status,
                    old_revoked,
                },
                end,
            )?;
            Ok(())
        }
        Frame::Arm {
            b: candidate,
            challenge: echo,
            attempt,
            key,
            hash,
            millis,
        } => {
            child_arm(
                entry, hello, input, out, b, challenge, candidate, echo, attempt, key, hash,
                millis, false,
            )
            .await
        }
        Frame::ArmUpgrade {
            b: candidate,
            challenge: echo,
            attempt,
            key,
            hash,
            millis,
        } => {
            child_arm(
                entry, hello, input, out, b, challenge, candidate, echo, attempt, key, hash,
                millis, true,
            )
            .await
        }
        _ => Err(BAD),
    }
}

#[allow(clippy::too_many_arguments)]
async fn child_arm(
    entry: Instant,
    hello: Instant,
    input: io::Stdin,
    mut out: io::Stdout,
    b: Uuid,
    challenge: Uuid,
    candidate: Uuid,
    echo: Uuid,
    attempt: Uuid,
    key: String,
    hash: String,
    millis: u64,
    allow_upgrade: bool,
) -> R<()> {
    require(echo == challenge && candidate == b && !attempt.is_nil())?;
    let (end, (s, site, lock)) = admit_arm(entry, hello, millis, Instant::now(), |end| {
        Ok((end, open_offline(true, allow_upgrade)?))
    })?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let signal = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        flag.store(true, Ordering::Release);
    });
    // Monitor the same input while admitting the database. EOF or an
    // out-of-order frame cancels future work, never dispatches another ARM.
    let monitor = cancelled.clone();
    let prepared = Arc::new(AtomicBool::new(false));
    let ready = prepared.clone();
    let disconnected = cancelled.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let mut input = input;
            let frame = receive(&mut input);
            let result = frame.and_then(|frame| {
                require(ready.load(Ordering::Acquire))?;
                accept_activation(frame, b, attempt, Instant::now(), end)
            });
            if result.is_err() {
                disconnected.store(true, Ordering::Release)
            }
            let _ = tx.send(result);
        })
        .map_err(|_| FAIL)?;
    let (k, raw) = s.pending().ok_or(BAD)?;
    require(k == key && sha256_lower_hex(raw) == hash)?;
    let p = Pending::parse_with_upgrade(&s, allow_upgrade)?;
    site.git(end).await?;
    let (actual, selector) = site.offline(&s, attempt, b, allow_upgrade)?;
    require(p == actual && lock.verify())?;
    let delivery_binding = site.delivery_binding()?;

    // Pre-promotion read-only check BEFORE `lock.promote(b)`!
    // If reader is expired, revoked, clock-faulted, or lacks margin to cover this
    // resume window, refuse WITHOUT mutating daemon.lock or creating SQLite sidecars!
    let precheck_target = ReaderTarget {
        project_id: ProjectId(site.t.target.project_id),
        workspace_id: WorkspaceId(site.t.target.workspace_id),
        principal_id: PrincipalId(site.t.target.principal_id),
        credential_id: CredentialId(selector),
        delivery_binding: delivery_binding.clone(),
    };
    let precheck_res = mnemosyne_daemon::reissue::offline_precheck_resume(
        &site.paths,
        &p.old_auth_key,
        p.previous,
        &precheck_target,
        site.w.to_str().ok_or(BAD)?,
        &site.t.pins.workspace,
        allow_upgrade,
        false,
    );
    let precheck_reason: Option<&'static str> = match precheck_res {
        Ok(outcome) => match outcome.facts.status {
            DailyReaderStatus::Active => {
                let rem_budget_ms =
                    end.saturating_duration_since(Instant::now()).as_millis() as u64;
                if outcome
                    .facts
                    .remaining_ms_at_sample
                    .is_some_and(|ms| ms > rem_budget_ms)
                {
                    None
                } else {
                    Some("reader_expired")
                }
            }
            DailyReaderStatus::Expired => Some("reader_expired"),
            DailyReaderStatus::Blocked => {
                if outcome.facts.reasons.iter().any(|r| r == "clock_unknown") {
                    Some("clock_unavailable")
                } else {
                    Some("reader_not_ready")
                }
            }
        },
        Err(_) => Some("reader_not_ready"),
    };
    if let Some(reason) = precheck_reason {
        signal.abort();
        drop(lock);
        let _ = send_frame(
            &mut out,
            &Frame::PrecheckFailed {
                b,
                attempt,
                reason: reason.to_owned(),
            },
            end,
        );
        return Err(reason);
    }

    let site = Arc::new(site);
    let s = Arc::new(s);
    let p = Arc::new(p);
    let evidence = site.clone();
    let records = s.clone();
    let intent = p.clone();
    let t = &site.t.target;
    let admission = ResumeAdmission {
        readers: None,
        deadline: end.into_std(),
        previous: p.previous,
        candidate: b,
        selector,
        project: t.project_id,
        workspace: t.workspace_id,
        principal: t.principal_id,
        path: site.w.to_str().ok_or(BAD)?.to_owned(),
        key: site.t.pins.workspace.clone(),
        delivery_binding,
        allow_previous_control_head: allow_upgrade,
        auth_key: p.old_auth_key.clone(),
        check: Arc::new(move || {
            Instant::now() < end
                && records.verify_daily_state().is_ok()
                && evidence.current(&records, &intent) == Ok(selector)
                && !monitor.load(Ordering::Acquire)
                && Instant::now() < end
        }),
    };
    let lock = lock
        .promote(b, || {
            s.verify_daily_state().is_ok()
                && !cancelled.load(Ordering::Acquire)
                && Instant::now() < end
        })
        .map_err(|_| FAIL)?;
    let daemon = RunningDaemon::start_resume(site.paths.clone(), lock, &admission)
        .await
        .map_err(|_| FAIL)?;
    let mut signal = signal;
    let activate = async {
        let auth = site.published(&s, &p)?;
        site.c.unlock().map_err(|_| FAIL)?;
        require(!cancelled.load(Ordering::Acquire))?;
        prepared.store(true, Ordering::Release);
        send_frame(&mut out, &Frame::Prepared { b, attempt }, end)?;
        tokio::select! {
            res=tokio::time::timeout_at(end,rx)=>res.map_err(|_|FAIL)?.map_err(|_|FAIL)??,
            _=&mut signal=>return Err(FAIL)
        }
        live(end)?;
        site.git(end).await?;
        require(site.published(&s, &p)? == auth)?;
        live(end)?;
        daemon.activate_resume(&admission).await.map_err(|_| FAIL)
    }
    .await;
    signal.abort();
    if activate.is_err() {
        let _ = tokio::time::timeout(Duration::from_secs(5), daemon.shutdown()).await;
        return Err(FAIL);
    }
    // The transition is irreversible even if the acknowledgment is lost.
    let _ = send_frame(&mut out, &Frame::Active { b, attempt }, end);
    drop(admission);
    drop(site);
    drop(s);
    daemon.run_until_shutdown().await.map_err(|_| FAIL)
}

async fn run_offline_upgrade_step(end: Instant, cancelled: &AtomicBool) -> R<bool> {
    let allowed = || !cancelled.load(Ordering::Acquire) && Instant::now() < end;
    let (s, site, lock) = open_offline(false, true)?;
    site.git(end).await?;
    let _ = site.stopped_with_options(&s, true, true)?;
    let ver = site.db_schema_version()?;
    require(ver == 13 || ver == 14)?;
    drop(lock);
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| FAIL)?;
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| FAIL)?;
    let (input, Frame::Hello { b, challenge }) = recv_frame(input, end).await? else {
        return Err(FAIL);
    };
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    require(millis > 0 && allowed())?;
    send_frame(
        &mut output,
        &Frame::UpgradeV13 {
            b,
            challenge,
            millis,
        },
        end,
    )?;
    let (_, frame) = recv_frame(input, end).await?;
    let Frame::Upgraded {
        b: resp_b,
        skip_reissue,
    } = frame
    else {
        return Err(FAIL);
    };
    require(resp_b == b)?;
    drop(output);
    let wait_end = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().is_ok_and(|s| s.is_some()) {
            break;
        }
        if Instant::now() >= wait_end || Instant::now() >= end {
            return Err(FAIL);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    require(site.db_schema_version()? == 14)?;
    Ok(skip_reissue)
}

async fn parent(
    entry: Instant,
    allow_upgrade: bool,
    phase: &mut &'static str,
    cancelled: &AtomicBool,
) -> R<()> {
    let end = entry + TOTAL;
    let pre = entry + Duration::from_secs(5);
    let allowed = || !cancelled.load(Ordering::Acquire) && Instant::now() < end;
    let (mut s, site, lock) = open_offline(false, allow_upgrade)?;
    site.git(pre).await?;
    let (_, selector, old_auth, slot) = site.stopped_with_options(&s, allow_upgrade, false)?;
    let is_upgrade_handoff = s.upgrade_handoff_bytes().is_some();
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| FAIL)?;
    live(pre)?;
    require(allowed())?;
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| FAIL)?;
    let (input, Frame::Hello { b, challenge }) = recv_frame(input, end).await? else {
        return Err(FAIL);
    };
    require(
        !challenge.is_nil()
            && !b.is_nil()
            && b != site.t.target.expected_instance
            && child.try_wait().map_err(|_| FAIL)?.is_none(),
    )?;
    site.git(end).await?;
    let attempt = Uuid::new_v4();
    let (p, id) = site.offline(&s, attempt, b, allow_upgrade)?;
    require(
        id == selector && p.old_auth_key == old_auth && p.agent_slot_key == slot && lock.verify(),
    )?;
    require(child.try_wait().map_err(|_| FAIL)?.is_none())?;
    let bytes = encode(&p)?;
    *phase = "intent_unknown";
    if is_upgrade_handoff {
        s.commit_upgrade_resume(bytes, false, || lock.verify() && allowed())
            .map_err(|_| FAIL)?;
    } else {
        s.commit_resume(bytes, false, || lock.verify() && allowed())
            .map_err(|_| FAIL)?;
    }
    require(Pending::parse_with_upgrade(&s, allow_upgrade)? == p)?;
    let (key, raw) = s.pending().ok_or(BAD)?;
    let key = key.to_owned();
    let hash = sha256_lower_hex(raw);
    let lock_path = site.paths.lock_file.clone();
    let lock_key = site.t.pins.daemon_lock.clone();
    drop(lock);
    drop(site);
    require(child.try_wait().map_err(|_| FAIL)?.is_none())?;
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    require(millis > 0 && allowed())?;
    *phase = "start_unknown";
    let arm_frame = if allow_upgrade {
        Frame::ArmUpgrade {
            b,
            attempt,
            challenge,
            key,
            hash,
            millis,
        }
    } else {
        Frame::Arm {
            b,
            attempt,
            challenge,
            key,
            hash,
            millis,
        }
    };
    send_frame(&mut output, &arm_frame, end)?;
    let received = recv_frame(input, end).await;
    if received.is_err() && child.try_wait().is_ok_and(|v| v.is_some()) {
        *phase = "start_failed";
        return Err(FAIL);
    }
    let (input, f) = received?;
    if let Frame::PrecheckFailed {
        b: fb,
        attempt: fa,
        reason,
    } = f
    {
        drop(output);
        if fb == b && fa == attempt {
            // Wait for child to exit, verify daemon.lock is still unpromoted (A), and discard pending!
            let wait_end = Instant::now() + Duration::from_secs(3);
            while child.try_wait().is_ok_and(|st| st.is_none()) && Instant::now() < wait_end {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if child.try_wait().is_ok_and(|st| st.is_some())
                && let Ok(site) = Site::open(&s)
                && site.c.try_lock().is_ok()
                && let Ok(mut held) = HeldExistingLock::try_lock_exclusive(&lock_path, &lock_key)
                && held
                    .read_diagnostic()
                    .is_ok_and(|diag| diag.instance_id == p.previous)
                && site
                    .offline(&s, p.attempt, p.candidate, allow_upgrade)
                    .is_ok_and(|(actual, _)| actual == p)
                && s.discard_unpromoted_any(|| held.verify_unchanged() && allowed())
                    .is_ok()
            {
                let static_reason = match reason.as_str() {
                    "reader_expired" => "reader_expired",
                    "clock_unavailable" => "clock_unavailable",
                    _ => "reader_not_ready",
                };
                *phase = "";
                return Err(static_reason);
            }
        }
        *phase = "start_unknown";
        return Err(FAIL);
    }
    require(f == Frame::Prepared { b, attempt })?;
    let site = Site::open(&s)?;
    site.c.try_lock().map_err(|_| "busy")?;
    let ctrl = site.observe(&s, &p, end).await?;
    let auth = site.published(&s, &p)?;
    require(
        child.try_wait().map_err(|_| FAIL)?.is_none() && allowed() && reserve(Instant::now(), end),
    )?;
    *phase = "activation_unknown";
    send_frame(&mut output, &Frame::Activate { b, attempt }, end)?;
    let (_, f) = recv_frame(input, end).await?;
    require(f == Frame::Active { b, attempt })?;
    *phase = "profile_unknown";
    site.git(end).await?;
    let valid = || {
        ctrl.verify_unchanged().is_ok()
            && inspect_private_single_link_key(&site.paths.secret_file).as_ref() == Ok(&auth)
            && allowed()
    };
    require(
        child.try_wait().map_err(|_| FAIL)?.is_none() && site.published(&s, &p)? == auth && valid(),
    )?;
    complete(&mut s, &site, &p, allow_upgrade, valid, phase)?;
    Ok(())
}
fn complete(
    s: &mut Store,
    site: &Site,
    p: &Pending,
    allow_upgrade: bool,
    valid: impl Fn() -> bool,
    phase: &mut &'static str,
) -> R<()> {
    let verify = |s: &Store| -> R<()> {
        require(
            Pending::parse_with_upgrade(s, allow_upgrade)? == *p
                && site.published(s, p).is_ok()
                && valid(),
        )
    };
    let classify = |e| {
        if e == Failure::PublishUnknown {
            "outcome_unknown"
        } else {
            FAIL
        }
    };
    verify(s)?;
    let is_upgrade_handoff = s.upgrade_handoff_bytes().is_some();
    if profile(s)?.target.expected_instance == p.previous {
        if is_upgrade_handoff {
            s.commit_upgrade_resume(next(s, p.candidate)?, true, &valid)
                .map_err(classify)?;
        } else {
            s.commit_resume(next(s, p.candidate)?, true, &valid)
                .map_err(classify)?;
        }
    }
    *phase = "cleanup_unknown";
    let steps = if active_handoff(s, allow_upgrade).is_some() {
        2
    } else {
        1
    };
    for _ in 0..steps {
        verify(s)?;
        require(profile(s)?.target.expected_instance == p.candidate)?;
        if allow_upgrade {
            s.finish_upgrade_resume_step(&valid).map_err(classify)?;
        } else {
            s.finish_resume_step(&valid).map_err(classify)?;
        }
    }
    require(
        s.pending().is_none()
            && s.handoff_bytes().is_none()
            && s.upgrade_handoff_bytes().is_none()
            && profile(s)?.target.expected_instance == p.candidate
            && site.published(s, p).is_ok()
            && valid(),
    )
}
fn finish(reason: &str, json: bool) -> ExitCode {
    let (code, result, binding, next) = match reason {
        "verified" => (0, "ready", "switched", "status"),
        "invalid_input" => (2, "invalid", "unknown", "check_input"),
        "reader_expired" => (3, "attention", "unchanged", "resume_reissue"),
        "upgrade_required" => (3, "attention", "unchanged", "resume_upgrade_reissue"),
        "old_slot_cleanup_failed" | "old_slot_changed" | "new_slot_missing" => {
            (3, "attention", "unchanged", "inspect")
        }
        "unavailable" => (1, "failed", "unknown", "inspect"),
        "start_failed" => (1, "failed", "unchanged", "inspect"),
        "cleanup_unknown" => (1, "unknown", "switched", "status"),
        "profile_unknown" => (1, "unknown", "unknown", "status"),
        "intent_unknown" | "activation_unknown" | "start_unknown" | "outcome_unknown"
        | "delivery_unknown" => (1, "unknown", "unchanged", "reconcile"),
        _ => (3, "attention", "unknown", "inspect"),
    };
    let line = if json {
        serde_json::json!({"version":1,"action":"resume","result":result,"reason":reason,"binding":binding,"next":next}).to_string()
    } else {
        match (code, reason) {
            (0, _) => "启动已确认，请用 daily status 核对。".into(),
            (2, _) => "参数无效，请核对命令。".into(),
            (_, "reader_expired") => {
                "只读凭据已过期（未接管，原停机交接已保留），请执行 daily resume --reissue --confirm。".into()
            }
            (_, "upgrade_required") => {
                "检测到 v13 停机交接，请执行 daily resume --upgrade --reissue --confirm 完成迁移并换证。".into()
            }
            (_, "old_slot_changed") => {
                "DB 已撤销旧证并提交新证，但旧凭据槽已被未知对象替换；已拒绝删除且未清除未决记录，请人工核查。".into()
            }
            (_, "old_slot_cleanup_failed") => {
                "DB 已撤销旧证且配置已切到新证，但旧凭据槽清理失败；已保留未决记录，请排除占用后执行 daily reconcile --confirm。".into()
            }
            (_, "new_slot_missing") => {
                "DB 已提交新证，但新凭据槽缺失或校验失败；已保留旧配置与旧槽且未清除未决记录，请人工核查。".into()
            }
            _ => format!("启动未确认（{reason}），请保留现场并用 daily status / reconcile 核对。"),
        }
    };
    if writeln!(io::stdout().lock(), "{line}").is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(code)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResumeMode {
    Normal,
    Reissue,
    UpgradeReissue,
}

fn parse_resume_mode(args: &[&[u8]]) -> Option<ResumeMode> {
    let rest = args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(args);
    let flags = rest.strip_prefix(&[b"daily".as_slice(), b"resume".as_slice()])?;
    let mut confirm = false;
    let mut reissue = false;
    let mut upgrade = false;
    for flag in flags {
        match *flag {
            b"--confirm" if !confirm => confirm = true,
            b"--reissue" if !reissue => reissue = true,
            b"--upgrade" if !upgrade => upgrade = true,
            _ => return None,
        }
    }
    if !confirm {
        return None;
    }
    match (upgrade, reissue) {
        (false, false) => Some(ResumeMode::Normal),
        (false, true) => Some(ResumeMode::Reissue),
        (true, true) => Some(ResumeMode::UpgradeReissue),
        (true, false) => None, // `--upgrade` requires `--reissue` per Design §5.3
    }
}

pub(in crate::daily) fn dispatch(
    args: &[&[u8]],
    json: bool,
    entry: Instant,
    internal: bool,
) -> ExitCode {
    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return if internal {
            ExitCode::FAILURE
        } else {
            finish("invalid_input", json)
        };
    }
    let mode = if internal {
        if !matches!(args, [b"__daily-resume-child"]) {
            return ExitCode::FAILURE;
        }
        ResumeMode::Normal
    } else {
        let Some(m) = parse_resume_mode(args) else {
            return finish("invalid_input", json);
        };
        m
    };
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return if internal {
            ExitCode::FAILURE
        } else {
            finish(FAIL, json)
        };
    };
    let code = if internal {
        if rt.block_on(child(entry)).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    } else {
        let mut phase = "";
        let total = if mode == ResumeMode::Normal {
            TOTAL
        } else {
            REISSUE_RESUME_TOTAL
        };
        let result = rt.block_on(async {
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let signal = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            });
            let work = async {
                match mode {
                    ResumeMode::Normal => parent(entry, false, &mut phase, &cancelled).await,
                    ResumeMode::Reissue => {
                        let end = entry + total;
                        super::reissue::run_offline_reissue_step(false, end, &cancelled).await?;
                        // Fresh independent native resume attempt after offline reissue completes!
                        parent(Instant::now(), false, &mut phase, &cancelled).await
                    }
                    ResumeMode::UpgradeReissue => {
                        let end = entry + total;
                        let skip_reissue = run_offline_upgrade_step(end, &cancelled).await?;
                        if !skip_reissue {
                            super::reissue::run_offline_reissue_step(true, end, &cancelled).await?;
                        }
                        // Fresh independent native resume attempt accepting 1.4 previous head once!
                        parent(Instant::now(), true, &mut phase, &cancelled).await
                    }
                }
            };
            tokio::select! {biased;
            _=signal=>Err(FAIL),
            _=tokio::time::sleep_until(entry+total)=>Err(FAIL),
            res=work=>res
            }
        });
        finish(
            match result {
                Ok(()) => "verified",
                Err(e) if phase.is_empty() => e,
                Err(_) => phase,
            },
            json,
        )
    };
    rt.shutdown_background();
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_arm_and_activation_share_hello_cutoff() {
        let parent_zero = Instant::now();
        let child_zero = parent_zero + Duration::from_secs(300);
        let at = |second| child_zero + Duration::from_secs(second);
        let dp = parent_zero + TOTAL;
        let r = (dp - (parent_zero + Duration::from_secs(6))).as_millis() as u64;
        let b = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let end = cutoff(at(3), at(4), r, at(8)).unwrap();
        assert_eq!(end, at(13));
        assert_eq!(cutoff(at(3), at(4), 15000, at(8)).unwrap(), at(18));
        for delay in [13, 14] {
            let mut admissions = 0;
            let result = admit_arm(at(3), at(4), r, at(delay), |_| {
                admissions += 1;
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(admissions, 0);
            let bytes = packet(&Frame::Activate { b, attempt }).unwrap();
            let frame = receive(&mut bytes.as_slice()).unwrap();
            assert!(accept_activation(frame, b, attempt, at(delay), end).is_err());
            assert!(before(at(delay), end).is_err());
        }
        assert!(accept_activation(Frame::Activate { b, attempt }, b, attempt, at(12), end).is_ok());
        assert!(
            accept_activation(Frame::Prepared { b, attempt }, b, attempt, at(12), end).is_err()
        );
        for millis in [0, 15001, u64::MAX] {
            assert!(cutoff(at(3), at(4), millis, at(8)).is_err())
        }
        assert!(cutoff(at(3), at(4), 1000, at(8)).is_err());
        assert!(reserve(at(12), end));
        assert!(!reserve(at(12) + Duration::from_nanos(1), end));
    }
    #[test]
    fn private_channel_rejects_partial_frame_and_bad_length() {
        let bytes = packet(&Frame::Hello {
            b: Uuid::new_v4(),
            challenge: Uuid::new_v4(),
        })
        .unwrap();
        for n in 0..bytes.len() {
            assert!(receive(&mut &bytes[..n]).is_err())
        }
        for n in [0u32, 1025, u32::MAX] {
            assert!(receive(&mut n.to_be_bytes().as_slice()).is_err())
        }
    }
}
