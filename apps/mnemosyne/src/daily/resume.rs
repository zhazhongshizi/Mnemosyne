//! Single-use restart of a verified, normally parked synthetic reader.
use super::super::Outcome;
use super::*;
use mnemosyne_daemon::{ResumeAdmission, RunningDaemon};
use mnemosyne_platform::{
    endpoint::{publication_is_live, read_endpoint_checked},
    lock::ResumeLock,
};
use std::io::{IsTerminal, Read};
#[path = "reconcile.rs"]
pub(in crate::daily) mod reconcile;
type R<T> = Result<T, &'static str>;
const BAD: &str = "binding_changed";
const FAIL: &str = "unavailable";
const CONFIG: &str = "delivery_changed";
const TOTAL: Duration = Duration::from_secs(15);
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
struct Pending {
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
impl Pending {
    fn parse(s: &Store) -> R<Self> {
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
        if t.target.expected_instance == p.previous {
            require(
                s.profile_key() == Some(&p.profile_key)
                    && s.profile_sha256() == Some(p.profile_sha256.clone())
                    && s.handoff_bytes().is_some(),
            )?;
        } else {
            require(
                t.target.expected_instance == p.candidate
                    && s.profile_sha256() == Some(p.next_profile_sha256.clone()),
            )?
        }
        if let Some(raw) = s.handoff_bytes() {
            let h = Handoff::parse(raw).map_err(|_| BAD)?;
            require(
                s.handoff_key() == Some(&p.handoff_key)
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

struct Site {
    t: Profile,
    paths: ResolvedPaths,
    w: PathBuf,
    r: PathBuf,
    c: fs::File,
    ck: String,
}
impl Site {
    fn open(s: &Store) -> R<Self> {
        let t = profile(s)?;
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
    fn pins(&self, s: &Store) -> R<()> {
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
    async fn git(&self, end: Instant) -> R<()> {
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
    fn stopped(&self, s: &Store) -> R<(Handoff, Uuid, String, String)> {
        s.verify_resume().map_err(|_| BAD)?;
        let a = self.t.target.expected_instance;

        let raw = s.handoff_bytes().ok_or("not_parked")?;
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
        let mut header = [0; 100];
        fs::File::open(&self.paths.db_file)
            .and_then(|mut f| f.read_exact(&mut header))
            .map_err(|_| BAD)?;
        require(
            &header[..16] == b"SQLite format 3\0"
                && header[18..20] == [2, 2]
                && header[60..64] == 13u32.to_be_bytes()
                && &header[68..72] == b"MNEM",
        )?;
        Ok((h, id, old_auth_key, agent_slot_key))
    }
    fn offline(&self, s: &Store, attempt: Uuid, b: Uuid) -> R<(Pending, Uuid)> {
        let a = self.t.target.expected_instance;
        require(a != b && !b.is_nil() && !attempt.is_nil())?;
        let (h, id, old_auth_key, agent_slot_key) = self.stopped(s)?;
        let raw = s.handoff_bytes().ok_or(BAD)?;
        Ok((
            Pending {
                version: 1,
                attempt,
                previous: a,
                candidate: b,
                profile_key: h.profile_key,
                profile_sha256: h.profile_sha256,
                next_profile_sha256: sha256_lower_hex(&next(s, b)?),
                handoff_key: s.handoff_key().ok_or(BAD)?.into(),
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
        s.verify_resume().map_err(|_| BAD)?;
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
        let server = overview::observe_server(&query, &ctrl, end)
            .await
            .map_err(|_| FAIL)?;
        let report = OverviewCliReport::from_observations(server, Some(self.delivery()?.0.local))
            .map_err(|_| FAIL)?;
        qualify(report, Some(self.t.client), "existing").map_err(|_| "reader_not_ready")?;
        ctrl.verify_unchanged().map_err(|_| BAD)?;
        require(auth == self.published(s, p)?)?;
        live(end)?;
        Ok(ctrl)
    }
}
pub(in crate::daily) async fn pending_status(s: &Store, end: Instant) -> Outcome {
    let invalid = Outcome::error(1, "unknown", "resume_record_invalid");
    let Ok(p) = Pending::parse(s) else {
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
enum Frame {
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
async fn recv<T: Read + Send + 'static>(mut input: T, end: Instant) -> R<(T, Frame)> {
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
fn send(out: &mut impl Write, f: &Frame, end: Instant) -> R<()> {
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
fn open_offline(armed: bool) -> R<(Store, Site, ResumeLock)> {
    let mut s = Store::open().map_err(|_| FAIL)?;
    if s.load_resume().map_err(|_| BAD)? != armed {
        return Err("pending");
    }
    if s.handoff_bytes().is_none() {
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
    s.verify_resume().map_err(|_| BAD)?;
    Ok((s, site, lock))
}
async fn child(entry: Instant) -> R<()> {
    require(!io::stdin().is_terminal() && !io::stdout().is_terminal())?;
    let b = Uuid::new_v4();
    let challenge = Uuid::new_v4();
    let mut out = io::stdout();
    let bytes = packet(&Frame::Hello { b, challenge })?;
    let initial = entry + TOTAL;
    live(initial)?;
    let hello = Instant::now();
    out.write_all(&bytes)
        .and_then(|_| out.flush())
        .map_err(|_| FAIL)?;
    let (
        input,
        Frame::Arm {
            b: candidate,
            challenge: echo,
            attempt,
            key,
            hash,
            millis,
        },
    ) = recv(io::stdin(), initial).await?
    else {
        return Err(BAD);
    };
    require(echo == challenge && candidate == b && !attempt.is_nil())?;
    let (end, (s, site, lock)) = admit_arm(entry, hello, millis, Instant::now(), |end| {
        Ok((end, open_offline(true)?))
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
    let p = Pending::parse(&s)?;
    site.git(end).await?;
    let (actual, selector) = site.offline(&s, attempt, b)?;
    require(p == actual && lock.verify())?;
    let site = Arc::new(site);
    let s = Arc::new(s);
    let p = Arc::new(p);
    let evidence = site.clone();
    let records = s.clone();
    let intent = p.clone();
    let t = &site.t.target;
    let admission = ResumeAdmission {
        deadline: end.into_std(),
        previous: p.previous,
        candidate: b,
        selector,
        project: t.project_id,
        workspace: t.workspace_id,
        principal: t.principal_id,
        path: site.w.to_str().ok_or(BAD)?.to_owned(),
        key: site.t.pins.workspace.clone(),
        auth_key: p.old_auth_key.clone(),
        check: Arc::new(move || {
            Instant::now() < end
                && records.verify_resume().is_ok()
                && evidence.current(&records, &intent) == Ok(selector)
                && !monitor.load(Ordering::Acquire)
                && Instant::now() < end
        }),
    };
    let lock = lock
        .promote(b, || {
            s.verify_resume().is_ok() && !cancelled.load(Ordering::Acquire) && Instant::now() < end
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
        send(&mut out, &Frame::Prepared { b, attempt }, end)?;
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
    let _ = send(&mut out, &Frame::Active { b, attempt }, end);
    drop(admission);
    drop(site);
    drop(s);
    daemon.run_until_shutdown().await.map_err(|_| FAIL)
}

async fn parent(entry: Instant, phase: &mut &'static str, cancelled: &AtomicBool) -> R<()> {
    let end = entry + TOTAL;
    let pre = entry + Duration::from_secs(5);
    let allowed = || !cancelled.load(Ordering::Acquire) && Instant::now() < end;
    let (mut s, site, lock) = open_offline(false)?;
    site.git(pre).await?;
    let (_, selector, old_auth, slot) = site.stopped(&s)?;
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| FAIL)?;
    live(pre)?;
    require(allowed())?;
    #[allow(unused_mut)]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| FAIL)?;
    let (input, Frame::Hello { b, challenge }) = recv(input, end).await? else {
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
    let (p, id) = site.offline(&s, attempt, b)?;
    require(
        id == selector && p.old_auth_key == old_auth && p.agent_slot_key == slot && lock.verify(),
    )?;
    require(child.try_wait().map_err(|_| FAIL)?.is_none())?;
    let bytes = encode(&p)?;
    *phase = "intent_unknown";
    s.commit_resume(bytes, false, || lock.verify() && allowed())
        .map_err(|_| FAIL)?;
    require(Pending::parse(&s)? == p)?;
    let (key, raw) = s.pending().ok_or(BAD)?;
    let key = key.to_owned();
    let hash = sha256_lower_hex(raw);
    drop(lock);
    drop(site);
    require(child.try_wait().map_err(|_| FAIL)?.is_none())?;
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    require(millis > 0 && allowed())?;
    *phase = "start_unknown";
    send(
        &mut output,
        &Frame::Arm {
            b,
            attempt,
            challenge,
            key,
            hash,
            millis,
        },
        end,
    )?;
    let received = recv(input, end).await;
    if received.is_err() && child.try_wait().is_ok_and(|v| v.is_some()) {
        *phase = "start_failed";
        return Err(FAIL);
    }
    let (input, f) = received?;
    require(f == Frame::Prepared { b, attempt })?;
    let site = Site::open(&s)?;
    site.c.try_lock().map_err(|_| "busy")?;
    let ctrl = site.observe(&s, &p, end).await?;
    let auth = site.published(&s, &p)?;
    require(
        child.try_wait().map_err(|_| FAIL)?.is_none() && allowed() && reserve(Instant::now(), end),
    )?;
    *phase = "activation_unknown";
    send(&mut output, &Frame::Activate { b, attempt }, end)?;
    let (_, f) = recv(input, end).await?;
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
    complete(&mut s, &site, &p, valid, phase)?;
    Ok(())
}
fn complete(
    s: &mut Store,
    site: &Site,
    p: &Pending,
    valid: impl Fn() -> bool,
    phase: &mut &'static str,
) -> R<()> {
    let verify = |s: &Store| -> R<()> {
        require(Pending::parse(s)? == *p && site.published(s, p).is_ok() && valid())
    };
    let classify = |e| {
        if e == Failure::PublishUnknown {
            "outcome_unknown"
        } else {
            FAIL
        }
    };
    verify(s)?;
    if profile(s)?.target.expected_instance == p.previous {
        s.commit_resume(next(s, p.candidate)?, true, &valid)
            .map_err(classify)?;
    }
    *phase = "cleanup_unknown";
    for _ in 0..if s.handoff_bytes().is_some() { 2 } else { 1 } {
        verify(s)?;
        require(profile(s)?.target.expected_instance == p.candidate)?;
        s.finish_resume_step(&valid).map_err(classify)?;
    }
    require(
        s.pending().is_none()
            && s.handoff_bytes().is_none()
            && profile(s)?.target.expected_instance == p.candidate
            && site.published(s, p).is_ok()
            && valid(),
    )
}
fn finish(reason: &str, json: bool) -> ExitCode {
    let (code, result, binding, next) = match reason {
        "verified" => (0, "ready", "switched", "status"),
        "invalid_input" => (2, "invalid", "unknown", "check_input"),
        "unavailable" => (1, "failed", "unknown", "inspect"),
        "start_failed" => (1, "failed", "unchanged", "inspect"),
        "cleanup_unknown" => (1, "unknown", "switched", "status"),
        "profile_unknown" => (1, "unknown", "unknown", "status"),
        "intent_unknown" | "activation_unknown" | "start_unknown" => {
            (1, "unknown", "unchanged", "status")
        }
        _ => (3, "attention", "unknown", "inspect"),
    };
    let line = if json {
        serde_json::json!({"version":1,"action":"resume","result":result,"reason":reason,"binding":binding,"next":next}).to_string()
    } else {
        match code {
            0 => "启动已确认，请用 daily status 核对。".into(),
            2 => "参数无效，请核对命令。".into(),
            _ => format!("启动未确认（{reason}），请保留现场并用 daily status 核对。"),
        }
    };
    if writeln!(io::stdout().lock(), "{line}").is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(code)
}
pub(in crate::daily) fn dispatch(
    args: &[&[u8]],
    json: bool,
    entry: Instant,
    internal: bool,
) -> ExitCode {
    let valid = if internal {
        matches!(args, [b"__daily-resume-child"])
    } else {
        matches!(
            args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(args),
            [b"daily", b"resume", b"--confirm"]
        )
    };
    if !valid || env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return if internal {
            ExitCode::FAILURE
        } else {
            finish("invalid_input", json)
        };
    }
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
        let result = rt.block_on(async {
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let signal = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            });
            tokio::select! {biased;
            _=signal=>Err(FAIL),
            _=tokio::time::sleep_until(entry+TOTAL)=>Err(FAIL),
            res=parent(entry,&mut phase,&cancelled)=>res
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
