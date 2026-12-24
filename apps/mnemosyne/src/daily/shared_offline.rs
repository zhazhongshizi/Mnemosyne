//! Offline maintenance retains A's lock and diagnostic. Never promote here.
use super::*;

pub(in crate::daily::park::resume) async fn maintenance(
    input: io::Stdin,
    mut out: io::Stdout,
    b: Uuid,
    client: Client,
    operation_id: Uuid,
    reconcile: bool,
    end: Instant,
) -> R<()> {
    let s = load()?;
    let t = Roster::parse(s.bytes().ok_or(BAD)?)?;
    let site = Arc::new(t.open(&s)?);
    let lock = Arc::new(original_lock(&site, &t)?);
    require(
        s.pending().is_none()
            && s.delivery_pending().is_none()
            && s.reissue_pending().is_some() == reconcile
            && site.db_schema_version()? == 14,
    )?;
    let member = t.selected(Some(client))?;
    let path = site.w.to_str().ok_or(BAD)?;
    if reconcile {
        let p = Intent::decode(&s)?;
        p.check(&site, &s, &t)?;
        let change = p.change.as_ref().ok_or(BAD)?;
        require(
            p.client == client
                && change.operation_id == operation_id
                && p.parked.is_some()
                && lock.verify(),
        )?;
        let id = CredentialId(change.new_credential_id.ok_or(BAD)?);
        live(end)?;
        let info = backend::offline_reconcile_readers_status(
            &site.paths,
            &p.objects.auth_key,
            t.expected_instance,
            operation_id,
            change.readers.clone(),
            member.principal_id,
            id,
            path,
            &t.pins.workspace,
            false,
        )
        .await
        .map_err(|_| FAIL)?;
        p.check(&site, &s, &t)?;
        s.verify_daily_state().map_err(|_| BAD)?;
        let mut state = info.state;
        if state != ReissueDbState::Committed {
            require(
                p.plan.is_none()
                    && p.before.as_ref().is_some_and(|e| e.current(&t))
                    && lock.verify(),
            )?;
            live(end)?;
            state = backend::offline_reconcile_readers_cleanup(
                &site.paths,
                &p.objects.auth_key,
                t.expected_instance,
                operation_id,
                change.readers.clone(),
                member.principal_id,
                id,
                path,
                &t.pins.workspace,
                false,
            )
            .await
            .map_err(|_| FAIL)?;
        }
        p.check(&site, &s, &t)?;
        require(lock.verify())?;
        drop(lock);
        send_frame(
            &mut out,
            &Frame::ReissueStatus {
                b,
                state,
                auth_version: info.auth_version,
                approved_ttl_seconds: info.approved_ttl_seconds,
                new_status: info.new_status,
                old_revoked: info.old_revoked,
            },
            end,
        )?;
        return Ok(());
    }
    let h = Parked::read(&site, &s, &t)?;
    let before = Evidence::sample(&site, &t, end).await?;
    require(
        h.delivery.baseline(&before)
            && before
                .members
                .iter()
                .any(|m| m.client == client && m.matched),
    )?;
    let readers = reader_set(&t, &before)?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    let handler = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal.store(true, Ordering::Release)
    });
    let guard = {
        let lock = lock.clone();
        let cancel = cancelled.clone();
        move || lock.verify() && Instant::now() < end && !cancel.load(Ordering::Acquire)
    };
    let (session, id, auth_version, approved_ttl_seconds) =
        backend::OfflineReissueSession::prepare_readers(
            site.paths.clone(),
            &h.objects.auth_key,
            t.expected_instance,
            readers.clone(),
            member.principal_id,
            path.into(),
            t.pins.workspace.clone(),
            false,
            guard,
        )
        .await
        .map_err(|_| "reader_not_ready")?;
    let verify = async {
        send_frame(
            &mut out,
            &Frame::ReissuePrepared {
                b,
                operation_id,
                new_credential_id: id.0,
                auth_version,
                approved_ttl_seconds,
            },
            end,
        )?;
        let (
            _,
            Frame::ReissueCommit {
                b: cb,
                operation_id: co,
                new_credential_id: ci,
                pending_key,
                pending_sha256,
            },
        ) = recv_frame(input, end).await?
        else {
            return Err(BAD);
        };
        require(cb == b && co == operation_id && ci == id.0)?;
        let fresh = load()?;
        let p = Intent::decode(&fresh)?;
        let original_handoff = (
            s.handoff_key().ok_or(BAD)?.to_owned(),
            sha256_lower_hex(s.handoff_bytes().ok_or(BAD)?),
        );
        require(
            p.client == client
                && p.operation_id == operation_id
                && p.kind == Kind::Reissue
                && p.before.as_ref() == Some(&before)
                && p.approved_ttl_seconds == Some(approved_ttl_seconds)
                && p.objects == h.objects
                && p.parked == Some(original_handoff)
                && p.instance == t.expected_instance
                && p.members == t.members
                && p.principal == Some(member.principal_id)
                && p.plan.is_none()
                && fresh.reissue_pending().is_some_and(|(key, raw)| {
                    key == pending_key && sha256_lower_hex(raw) == pending_sha256
                }),
        )?;
        let c = p.change.as_ref().ok_or(BAD)?;
        let expected_action = ReaderAction::Reissue {
            expected_auth_version: auth_version,
            requested_ttl_seconds: TTL,
        };
        require(
            c.valid()
                && c.phase == Phase::Commit
                && c.operation_id == operation_id
                && c.principal_id == member.principal_id
                && c.readers == readers
                && c.new_credential_id == Some(id.0)
                && c.action == expected_action,
        )?;
        require(before == Evidence::sample(&site, &t, end).await? && lock.verify())?;
        Ok(fresh)
    }
    .await;
    let Ok(fresh) = verify else {
        handler.abort();
        session.abort_and_close().await;
        return Err(BAD);
    };
    let ok = {
        let lock = lock.clone();
        let site = site.clone();
        let t = t.clone();
        let h = h.clone();
        move || {
            Instant::now() < end
                && !cancelled.load(Ordering::Acquire)
                && lock.verify()
                && fresh.verify_daily_state().is_ok()
                && h.objects.matches(&site, &fresh)
                && audit_runtime_dir_stopped(&site.paths, Some(&h.objects.auth_key)).is_ok()
                && matches!(inspect_shutdown_receipt(&site.paths,t.expected_instance),ShutdownReceiptCheck::Clean{key,sha256} if key==h.shutdown_key && sha256==h.shutdown_sha256)
                && before.current(&t)
                && Instant::now() < end
        }
    };
    let committed = session
        .commit_and_close(operation_id, ok)
        .await
        .map_err(|_| UNKNOWN)?;
    handler.abort();
    let fresh = load()?;
    h.check(&site, &fresh, &t)?;
    require(lock.verify())?;
    drop(lock);
    send_frame(
        &mut out,
        &Frame::ReissueCommitted {
            b,
            operation_id,
            new_credential_id: id.0,
            expires_at_ms: committed.expires_at_ms,
        },
        end,
    )
}

pub(in crate::daily::park::resume::shared) async fn run(
    mut s: Store,
    site: Site,
    t: Roster,
    r: &mut Report,
    end: Instant,
    cancel: &AtomicBool,
    reconcile: bool,
) -> R<()> {
    let lock = original_lock(&site, &t)?;
    require(site.db_schema_version()? == 14)?;
    let mut p = if reconcile {
        let p = Intent::decode(&s)?;
        p.check(&site, &s, &t)?;
        p
    } else {
        let h = Parked::read(&site, &s, &t)?;
        let member = t.selected(r.client)?;
        let before = Evidence::sample(&site, &t, end).await?;
        require(
            h.delivery.baseline(&before)
                && before
                    .members
                    .iter()
                    .any(|m| m.client == member.client && m.matched),
        )?;
        let mut p = Intent::initial(&site, &s, &t, member.client, Uuid::new_v4())?;
        p.kind = Kind::Reissue;
        p.before = Some(before);
        p.principal = Some(member.principal_id);
        p
    };
    r.service = "parked";
    r.client = Some(p.client);
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| FAIL)?;
    let allowed = || Instant::now() < end && !cancel.load(Ordering::Acquire);
    let operation_id = p.operation_id;
    let member = t.selected(Some(p.client))?;
    require(lock.verify() && allowed())?;
    drop(lock);
    #[cfg_attr(windows, allow(unused_mut))]
    let (mut child, input, mut output) =
        mnemosyne_platform::process::spawn_resume(&exe).map_err(|_| FAIL)?;
    let (input, Frame::Hello { b, challenge }) = recv_frame(input, end).await? else {
        return Err(FAIL);
    };
    require(!b.is_nil() && !challenge.is_nil() && b != t.expected_instance && allowed())?;
    let millis = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    send_frame(
        &mut output,
        &Frame::SharedMaintenance {
            b,
            challenge,
            millis,
            client: p.client,
            operation_id,
            reconcile,
        },
        end,
    )?;
    let (input, reply) = recv_frame(input, end).await.map_err(|_| {
        if reconcile {
            UNKNOWN
        } else {
            "reader_not_ready"
        }
    })?;
    let committed = if reconcile {
        let Frame::ReissueStatus {
            b: fb,
            state,
            auth_version,
            approved_ttl_seconds,
            old_revoked,
            ..
        } = reply
        else {
            return Err(UNKNOWN);
        };
        require(fb == b)?;
        if state == ReissueDbState::Committed {
            let change = p.change.as_ref().ok_or(BAD)?;
            require(
                old_revoked == Some(true)
                    && approved_ttl_seconds == p.approved_ttl_seconds
                    && matches!(change.action,ReaderAction::Reissue{expected_auth_version,..} if Some(expected_auth_version)==auth_version),
            )?;
            true
        } else {
            require(matches!(
                state,
                ReissueDbState::NotStarted | ReissueDbState::UncommittedCleaned
            ))?;
            false
        }
    } else {
        let Frame::ReissuePrepared {
            b: fb,
            operation_id: fo,
            new_credential_id,
            auth_version,
            approved_ttl_seconds,
        } = reply
        else {
            return Err(FAIL);
        };
        let before = p.before.as_ref().ok_or(BAD)?;
        require(
            b == fb
                && fo == operation_id
                && (1..=TTL).contains(&approved_ttl_seconds)
                && p.objects.matches(&site, &s)
                && before.current(&t)
                && allowed(),
        )?;
        let change = ReaderChange {
            readers: reader_set(&t, before)?,
            operation_id,
            principal_id: member.principal_id,
            old_credential_id: Some(
                before
                    .members
                    .iter()
                    .find(|m| m.client == member.client)
                    .ok_or(BAD)?
                    .selector,
            ),
            new_credential_id: Some(new_credential_id),
            action: ReaderAction::Reissue {
                expected_auth_version: auth_version,
                requested_ttl_seconds: TTL,
            },
            phase: Phase::Commit,
            confirm: true,
        };
        require(change.valid())?;
        p.change = Some(change);
        p.approved_ttl_seconds = Some(approved_ttl_seconds);
        p.save(&mut s, &allowed)?;
        r.pending = true;
        let (key, raw) = s.reissue_pending().ok_or(BAD)?;
        require(allowed() && before.current(&t) && p.objects.matches(&site, &s))?;
        send_frame(
            &mut output,
            &Frame::ReissueCommit {
                b,
                operation_id,
                new_credential_id,
                pending_key: key.into(),
                pending_sha256: sha256_lower_hex(raw),
            },
            end,
        )?;
        let (
            _,
            Frame::ReissueCommitted {
                b: cb,
                operation_id: co,
                new_credential_id: ci,
                ..
            },
        ) = recv_frame(input, end).await.map_err(|_| UNKNOWN)?
        else {
            return Err(UNKNOWN);
        };
        require(cb == b && co == operation_id && ci == new_credential_id)?;
        true
    };
    drop(output);
    while child.try_wait().map_err(|_| FAIL)?.is_none() {
        live(end)?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let lock = original_lock(&site, &t)?;
    p.check(&site, &s, &t)?;
    let safe = || allowed() && lock.verify();
    if !committed {
        require(p.plan.is_none() && p.before.as_ref().is_some_and(|e| e.current(&t)))?;
        s.clear_change(true, safe).map_err(|_| UNKNOWN)?;
        r.result = "parked";
        r.pending = false;
        r.reason = "aborted_clean";
        r.next = "resume_reissue";
        return Ok(());
    }
    finalize(&mut s, &site, &t, &mut p, None, r, end, &safe).await
}
