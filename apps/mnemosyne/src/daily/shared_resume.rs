//! One handshake and one boot for the entire declared reader set.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdmissionCheck {
    BeforeActivation,
    Reconcile,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    version: u8,
    attempt: Uuid,
    previous: Uuid,
    candidate: Uuid,
    handoff_key: String,
    handoff_sha256: String,
    original: Objects,
    next_profile_sha256: String,
    evidence: Evidence,
    selected: Vec<Uuid>,
}
impl Attempt {
    fn check(&self, s: &Store, t: &Roster) -> R<()> {
        require(
            self.version == 2
                && ![self.previous, self.attempt, self.candidate]
                    .iter()
                    .any(Uuid::is_nil)
                && self.previous != self.candidate
                && Pins::valid_key(&self.handoff_key)
                && is_lowercase_hex_64(&self.handoff_sha256)
                && Pins::valid_key(&self.original.auth_key)
                && Pins::valid_key(&self.original.profile_key)
                && is_lowercase_hex_64(&self.original.profile_sha256),
        )?;
        self.evidence.validate(t)?;
        let subset: Vec<_> = self
            .evidence
            .members
            .iter()
            .filter(|m| m.matched && self.selected.contains(&m.selector))
            .map(|m| m.selector)
            .collect();
        require(subset == self.selected)?;
        let mut after = t.clone();
        after.expected_instance = self.candidate;
        require(sha256_lower_hex(&encode(&after)?) == self.next_profile_sha256)?;
        if t.expected_instance == self.previous {
            require(
                s.profile_key() == Some(&self.original.profile_key)
                    && s.profile_sha256().as_ref() == Some(&self.original.profile_sha256)
                    && s.handoff_bytes().is_some(),
            )?;
        } else {
            require(
                t.expected_instance == self.candidate
                    && !self.selected.is_empty()
                    && s.profile_sha256().as_ref() == Some(&self.next_profile_sha256),
            )?;
        }
        if let Some(raw) = s.handoff_bytes() {
            let h: Parked = strict(raw)?;
            require(
                h.version == 2
                    && s.handoff_key() == Some(&self.handoff_key)
                    && sha256_lower_hex(raw) == self.handoff_sha256
                    && h.objects == self.original
                    && h.delivery.baseline(&self.evidence),
            )?;
        }
        Ok(())
    }
    fn read(s: &Store, t: &Roster) -> R<Self> {
        let p: Self = strict(s.pending().ok_or(BAD)?.1)?;
        p.check(s, t)?;
        Ok(p)
    }
    fn pins_held(&self, site: &Site, t: &Roster) -> bool {
        Store::open().is_ok_and(|s| self.current(site, &s, t))
    }
    fn current(&self, site: &Site, s: &Store, t: &Roster) -> bool {
        let paths = &site.paths;
        site.pins(s).is_ok()
            && site.ck == self.original.config_lock_key
            && inspect_existing_database_key(&paths.data_dir, &paths.db_file).as_ref()
                == Ok(&self.original.database_key)
            && self.evidence.current(t)
    }
    fn published(&self, site: &Site, s: &Store, t: &Roster) -> R<String> {
        s.verify_daily_state().map_err(|_| BAD)?;
        require(!self.selected.is_empty() && self.current(site, s, t))?;
        let paths = &site.paths;
        audit(site, t, true)?;
        audit_runtime_dir_running(paths, self.candidate).map_err(|_| BAD)?;
        let auth = inspect_private_single_link_key(&paths.secret_file).map_err(|_| BAD)?;
        let ep = read_endpoint_checked(paths).map_err(|_| BAD)?;
        require(
            auth != self.original.auth_key
                && ep.instance_id == self.candidate
                && ep.credential_generation == 1
                && !ep.credential_revoked
                && ep.credential_backend
                    == mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile
                && publication_is_live(paths, &ep),
        )?;
        Ok(auth)
    }
    fn offline(&self, site: &Site, s: &Store, t: &Roster) -> R<()> {
        self.check(s, t)?;
        require(t.expected_instance == self.previous && self.current(site, s, t))?;
        Parked::read(site, s, t)?;
        require(site.db_schema_version()? == 14)
    }
    async fn online(
        &self,
        site: &Site,
        s: &Store,
        t: &Roster,
        r: &mut Report,
        check: AdmissionCheck,
        end: Instant,
    ) -> R<(OverviewControl, String, Uuid)> {
        let auth = self
            .published(site, s, t)
            .map_err(|_| "publication_changed")?;
        let mut next = t.clone();
        next.expected_instance = self.candidate;
        let ctrl = control(site, s, &next, end).await?;
        let now = Evidence::sample(site, t, end).await?;
        if now != self.evidence {
            return Err(CONFIG);
        }
        let f = query(&ctrl, &next, reader_set(t, &now)?, end).await?;
        // Startup still admits every sealed reader. A lost ACK is a different
        // question: can a still-authorized member of that same sealed set
        // demonstrate that this publication is already past PREPARED?
        let active = |id: &Uuid| {
            f.members.iter().any(|m| {
                m.member.credential_id == *id && m.facts.status == DailyReaderStatus::Active
            })
        };
        if !f.admitted
            || (check == AdmissionCheck::BeforeActivation && !self.selected.iter().all(active))
        {
            return Err("reader_not_ready");
        }
        let witness = self
            .selected
            .iter()
            .copied()
            .find(active)
            .ok_or("reader_not_ready")?;
        r.members = rows(&now, &f);
        for (row, m) in r.members.iter_mut().zip(&now.members) {
            if !self.selected.contains(&m.selector) && row.next == "use" {
                row.next = "inspect"
            }
        }
        require(self.published(site, s, t)? == auth && ctrl.verify_unchanged().is_ok())?;
        Ok((ctrl, auth, witness))
    }
}

pub(in crate::daily::park::resume) async fn child_arm(
    input: io::Stdin,
    mut out: io::Stdout,
    b: Uuid,
    attempt: Uuid,
    key: String,
    hash: String,
    end: Instant,
) -> R<()> {
    live(end)?;
    let mut s = load()?;
    let t = Roster::parse(s.bytes().ok_or(BAD)?)?;
    let site = Arc::new(t.open(&s)?);
    site.c.try_lock().map_err(|_| "busy")?;
    let lock = original_lock(&site, &t)?;
    let (pk, raw) = s.pending().ok_or(BAD)?;
    require(pk == key && sha256_lower_hex(raw) == hash)?;
    let mut p = Attempt::read(&s, &t)?;
    require(p.selected.is_empty() && p.attempt == attempt && p.candidate == b)?;
    p.offline(&site, &s, &t)?;
    require(Evidence::sample(&site, &t, end).await? == p.evidence)?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let mut signal = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        flag.store(true, Ordering::Release)
    });
    let monitor = cancelled.clone();
    let prepared = Arc::new(AtomicBool::new(false));
    let ready = prepared.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let mut input = input;
            let result = receive(&mut input).and_then(|f| {
                require(ready.load(Ordering::Acquire))?;
                accept_activation(f, b, attempt, Instant::now(), end)
            });
            if result.is_err() {
                monitor.store(true, Ordering::Release)
            }
            let _ = tx.send(result);
        })
        .map_err(|_| FAIL)?;
    let set = reader_set(&t, &p.evidence)?;
    let deliverable: Vec<_> = p
        .evidence
        .members
        .iter()
        .filter(|m| m.matched)
        .map(|m| m.selector)
        .collect();
    let facts = mnemosyne_daemon::reissue::offline_precheck_readers(
        &site.paths,
        &p.original.auth_key,
        p.previous,
        &set,
        site.w.to_str().ok_or(BAD)?,
        &t.pins.workspace,
        &deliverable,
    );
    let mut reason = "reader_not_ready";
    if let Ok(f) = facts
        && f.admitted
        && f.matches(&set)
    {
        let margin = end.saturating_duration_since(Instant::now()).as_millis() as u64;
        p.selected = f
            .members
            .iter()
            .filter(|m| {
                deliverable.contains(&m.member.credential_id)
                    && m.facts.status == DailyReaderStatus::Active
                    && m.facts.remaining_ms_at_sample.is_some_and(|v| v > margin)
            })
            .map(|m| m.member.credential_id)
            .collect();
        if f.members
            .iter()
            .all(|m| m.facts.status == DailyReaderStatus::Expired)
        {
            reason = "reader_expired"
        }
    }
    let Some(first) = set
        .members
        .iter()
        .find(|m| p.selected.contains(&m.credential_id))
        .cloned()
    else {
        signal.abort();
        drop(lock);
        send_frame(
            &mut out,
            &Frame::PrecheckFailed {
                b,
                attempt,
                reason: reason.into(),
            },
            end,
        )?;
        return Err(reason);
    };
    let allowed = || !cancelled.load(Ordering::Acquire) && Instant::now() < end;
    p.offline(&site, &s, &t)?;
    s.select_resume_members(encode(&p)?, || {
        lock.verify() && allowed() && p.evidence.current(&t)
    })
    .map_err(|_| UNKNOWN)?;
    require(Attempt::read(&s, &t)? == p)?;
    let s = Arc::new(s);
    let admission = ResumeAdmission {
        deadline: end.into_std(),
        previous: p.previous,
        candidate: b,
        selector: first.credential_id,
        project: t.project_id,
        workspace: t.workspace_id,
        principal: first.principal_id,
        path: site.w.to_str().ok_or(BAD)?.into(),
        key: t.pins.workspace.clone(),
        delivery_binding: first.delivery_binding,
        allow_previous_control_head: false,
        auth_key: p.original.auth_key.clone(),
        readers: Some((set, p.selected.clone())),
        check: {
            let s = s.clone();
            let site = site.clone();
            let t = t.clone();
            let p = p.clone();
            let cancelled = cancelled.clone();
            Arc::new(move || {
                Instant::now() < end
                    && !cancelled.load(Ordering::Acquire)
                    && s.verify_daily_state().is_ok()
                    && p.pins_held(&site, &t)
                    && Instant::now() < end
            })
        },
    };
    let lock = lock
        .promote(b, || {
            allowed() && p.offline(&site, &s, &t).is_ok() && allowed()
        })
        .map_err(|_| FAIL)?;
    let daemon = RunningDaemon::start_resume(site.paths.clone(), lock, &admission)
        .await
        .map_err(|_| FAIL)?;
    let activated = async {
        let auth = p.published(&site, &s, &t)?;
        site.c.unlock().map_err(|_| FAIL)?;
        require(allowed())?;
        prepared.store(true, Ordering::Release);
        send_frame(
            &mut out,
            &Frame::SharedPrepared {
                b,
                attempt,
                selectors: p.selected.clone(),
            },
            end,
        )?;
        tokio::select! {
            result=tokio::time::timeout_at(end,rx)=>result.map_err(|_|FAIL)?.map_err(|_|FAIL)??,
            _=&mut signal=>return Err(FAIL)
        }
        require(
            Evidence::sample(&site, &t, end).await? == p.evidence
                && p.published(&site, &s, &t)? == auth
                && allowed(),
        )?;
        daemon.activate_resume(&admission).await.map_err(|_| FAIL)
    }
    .await;
    signal.abort();
    if activated.is_err() {
        let _ = tokio::time::timeout(Duration::from_secs(5), daemon.shutdown()).await;
        return Err(FAIL);
    }
    let _ = send_frame(&mut out, &Frame::Active { b, attempt }, end);
    drop(admission);
    drop(site);
    drop(s);
    daemon.run_until_shutdown().await.map_err(|_| FAIL)
}

pub(super) async fn parent(
    mut s: Store,
    site: Site,
    t: Roster,
    r: &mut Report,
    end: Instant,
    cancel: &AtomicBool,
) -> R<()> {
    let pre = end.min(Instant::now() + PARK_PREFLIGHT_BUDGET);
    let allowed = || Instant::now() < end && !cancel.load(Ordering::Acquire);
    require(
        s.pending().is_none() && s.delivery_pending().is_none() && s.reissue_pending().is_none(),
    )?;
    let lock = original_lock(&site, &t)?;
    let h = Parked::read(&site, &s, &t)?;
    r.service = "parked";
    let evidence = Evidence::sample(&site, &t, pre).await?;
    require(h.delivery.baseline(&evidence) && site.db_schema_version()? == 14)?;
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| FAIL)?;
    live(pre)?;
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| FAIL)?;
    let (input, Frame::Hello { b, challenge }) = recv_frame(input, end).await? else {
        return Err(FAIL);
    };
    require(
        !b.is_nil()
            && !challenge.is_nil()
            && b != t.expected_instance
            && child.try_wait().map_err(|_| FAIL)?.is_none(),
    )?;
    let attempt = Uuid::new_v4();
    let mut next = t.clone();
    next.expected_instance = b;
    let mut p = Attempt {
        version: 2,
        attempt,
        previous: t.expected_instance,
        candidate: b,
        handoff_key: s.handoff_key().ok_or(BAD)?.into(),
        handoff_sha256: sha256_lower_hex(s.handoff_bytes().ok_or(BAD)?),
        original: h.objects,
        next_profile_sha256: sha256_lower_hex(&encode(&next)?),
        evidence,
        selected: Vec::new(),
    };
    p.offline(&site, &s, &t)?;
    r.pending = true;
    s.commit_resume(encode(&p)?, false, || {
        allowed() && lock.verify() && p.pins_held(&site, &t)
    })
    .map_err(|_| UNKNOWN)?;
    require(Attempt::read(&s, &t)? == p)?;
    let (key, raw) = s.pending().ok_or(BAD)?;
    let frame = Frame::SharedArm {
        b,
        challenge,
        attempt,
        key: key.to_string(),
        hash: sha256_lower_hex(raw),
        millis: end.saturating_duration_since(Instant::now()).as_millis() as u64,
    };
    drop(lock);
    drop(site);
    require(allowed())?;
    r.service = "unknown";
    send_frame(&mut output, &frame, end)?;
    let (input, reply) = recv_frame(input, end).await.map_err(|_| "start_unknown")?;
    if let Frame::PrecheckFailed {
        b: fb,
        attempt: fa,
        reason,
    } = reply
    {
        require(fb == b && fa == attempt)?;
        drop(output);
        while child.try_wait().map_err(|_| FAIL)?.is_none() {
            live(end)?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let site = t.open(&s)?;
        site.c.try_lock().map_err(|_| "busy")?;
        let lock = original_lock(&site, &t)?;
        p.offline(&site, &s, &t)?;
        s.discard_unpromoted(|| lock.verify() && allowed() && p.pins_held(&site, &t))
            .map_err(|_| UNKNOWN)?;
        r.pending = false;
        r.service = "parked";
        return Err(if reason == "reader_expired" {
            "reader_expired"
        } else {
            "reader_not_ready"
        });
    }
    let Frame::SharedPrepared {
        b: fb,
        attempt: fa,
        selectors,
    } = reply
    else {
        return Err(UNKNOWN);
    };
    require(b == fb && fa == attempt && !selectors.is_empty())?;
    p.selected = selectors;
    let mut s = load()?;
    let site = t.open(&s)?;
    site.c.try_lock().map_err(|_| "busy")?;
    require(Attempt::read(&s, &t)? == p).map_err(|_| INSPECT)?;
    let (ctrl, auth, _) = p
        .online(&site, &s, &t, r, AdmissionCheck::BeforeActivation, end)
        .await?;
    require(
        child.try_wait().map_err(|_| FAIL)?.is_none() && allowed() && reserve(Instant::now(), end),
    )?;
    send_frame(&mut output, &Frame::Activate { b, attempt }, end)?;
    let (_, ack) = recv_frame(input, end)
        .await
        .map_err(|_| "activation_unknown")?;
    require(ack == Frame::Active { b, attempt })?;
    r.activated = true;
    r.service = "running";
    require(
        child.try_wait().map_err(|_| FAIL)?.is_none()
            && Evidence::sample(&site, &t, end).await? == p.evidence,
    )?;
    complete(&mut s, &site, &t, &p, r, || {
        allowed()
            && ctrl.verify_unchanged().is_ok()
            && inspect_private_single_link_key(&site.paths.secret_file).as_ref() == Ok(&auth)
    })
}

fn complete(
    s: &mut Store,
    site: &Site,
    t: &Roster,
    p: &Attempt,
    r: &mut Report,
    allowed: impl Fn() -> bool,
) -> R<()> {
    let check = |s: &Store| -> R<()> {
        let live_t = Roster::parse(s.bytes().ok_or(BAD)?)?;
        require(Attempt::read(s, &live_t)? == *p && p.published(site, s, t).is_ok() && allowed())
    };
    check(s)?;
    let mut next = t.clone();
    next.expected_instance = p.candidate;
    if t.expected_instance == p.previous {
        s.commit_resume(encode(&next)?, true, || allowed() && p.pins_held(site, t))
            .map_err(|_| UNKNOWN)?;
    }
    let steps = if s.handoff_bytes().is_some() { 2 } else { 1 };
    for _ in 0..steps {
        check(s)?;
        require(s.profile_sha256().as_ref() == Some(&p.next_profile_sha256))?;
        s.finish_resume_step(|| allowed() && p.pins_held(site, t))
            .map_err(|_| UNKNOWN)?;
    }
    require(
        p.published(site, s, t).is_ok()
            && s.pending().is_none()
            && s.handoff_bytes().is_none()
            && allowed(),
    )?;
    r.pending = false;
    r.result = "running";
    r.reason = "active_verified";
    r.next = "use";
    if p.selected.len() != t.members.len() || r.members.iter().any(|row| row.next != "use") {
        return Err("partial");
    }
    Ok(())
}
pub(super) async fn reconcile(
    mut s: Store,
    site: Site,
    t: Roster,
    r: &mut Report,
    end: Instant,
    cancel: &AtomicBool,
) -> R<()> {
    let p = Attempt::read(&s, &t)?;
    let allowed = || !cancel.load(Ordering::Acquire) && Instant::now() < end;
    match HeldExistingLock::try_lock_exclusive(&site.paths.lock_file, &t.pins.daemon_lock) {
        Ok(mut lock) => {
            let diag = lock.read_diagnostic().map_err(|_| BAD)?;
            if diag.instance_id == p.candidate || t.expected_instance == p.candidate {
                return Err("offline_progressed");
            }
            require(
                diag.instance_id == p.previous
                    && Evidence::sample(&site, &t, end).await? == p.evidence,
            )?;
            p.offline(&site, &s, &t)?;
            s.discard_unpromoted(|| lock.verify_unchanged() && allowed() && p.pins_held(&site, &t))
                .map_err(|_| UNKNOWN)?;
            Parked::read(&site, &s, &t)?;
            r.pending = false;
            r.service = "parked";
            r.result = "parked";
            r.reason = "original_handoff_preserved";
            r.next = "resume";
            Ok(())
        }
        Err(ExistingLockError::Busy) => {
            let (ctrl, auth, witness) = p
                .online(&site, &s, &t, r, AdmissionCheck::Reconcile, end)
                .await?;
            let valid = || {
                ctrl.verify_unchanged().is_ok()
                    && inspect_private_single_link_key(&site.paths.secret_file).as_ref()
                        == Ok(&auth)
                    && allowed()
                    && p.pins_held(&site, &t)
            };
            ctrl.confirm_active_reader_project(witness, t.project_id, end, || {
                valid() && s.verify_daily_state().is_ok()
            })
            .await
            .map_err(|_| "activation_unverified")?;
            require(valid() && Evidence::sample(&site, &t, end).await? == p.evidence)?;
            r.service = "running";
            r.activated = true;
            complete(&mut s, &site, &t, &p, r, || {
                ctrl.verify_unchanged().is_ok()
                    && inspect_private_single_link_key(&site.paths.secret_file).as_ref()
                        == Ok(&auth)
                    && allowed()
            })
        }
        _ => Err(BAD),
    }
}
