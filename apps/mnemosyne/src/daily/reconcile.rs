//! Reconcile only the already-recorded attempt, never launch or activate.
use super::*;
const INVALID: &str = "record_invalid";
const UNKNOWN: &str = "outcome_unknown";
const INSUFFICIENT: &str = "evidence_insufficient";

pub(in crate::daily) fn dispatch(args: &[&[u8]], json: bool, entry: Instant) -> ExitCode {
    let valid = matches!(
        args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(args),
        [b"daily", b"reconcile", b"--confirm"]
    ) && env::var_os(ENV_AUTH_TOKEN_VAR).is_none();
    let end = entry + Duration::from_secs(5);
    let reason = if !valid {
        "invalid_input"
    } else if let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        let result = rt.block_on(async {
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            let signal = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            });
            // All mutations run synchronously on this future under the original locks.
            tokio::select! {biased;
            _=signal=>Err(FAIL),
            _=tokio::time::sleep_until(end)=>Err(FAIL),
            res=run(end,&cancel)=>res,
            }
        });
        rt.shutdown_background();
        result.unwrap_or_else(|reason| reason)
    } else {
        FAIL
    };
    let (code, result, next) = match reason {
        "active_verified" => (0, "running", "use"),
        "original_handoff_preserved" => (0, "parked", "resume"),
        "no_pending" => (0, "unchanged", "status"),
        "no_pending_parked" => (0, "unchanged", "parked"),
        "invalid_input" => (2, "invalid", "check_input"),
        "busy"
        | "reader_not_ready"
        | "binding_changed"
        | "delivery_changed"
        | "offline_progressed"
        | "unsupported_backend" => (3, "attention", "inspect"),
        "not_committed" => (1, "failed", "inspect"),
        "online_unknown" => (1, "unknown", "status"),
        "offline_unknown" => (1, "unknown", "parked"),
        _ => (1, "unknown", "inspect"),
    };
    let reason = match reason {
        "no_pending_parked" => "no_pending",
        "online_unknown" | "offline_unknown" => UNKNOWN,
        x => x,
    };
    let line = if json {
        serde_json::json!({"version":1,"action":"reconcile","result":result,"reason":reason,"next":next}).to_string()
    } else {
        let hint = match next {
            "use" => "本轮已观察到激活，档案已收尾。后续访问仍需鉴权。",
            "resume" => "原停机交接仍在，需要启动时执行 daily resume --confirm。",
            "status" => "仅用 daily status 核对。",
            "parked" => "仅用 daily parked 核对。",
            "check_input" => "核对参数和环境覆盖。",
            _ => "保留现场，不自动重试。",
        };
        format!("{result} ({reason}) {hint}")
    };
    if writeln!(io::stdout().lock(), "{line}").is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(code)
}

// Compare against the entry snapshot, not the last partially committed step.
fn failure(original: &Store, site: &Site, online: bool) -> &'static str {
    if site.pins(original).is_err() {
        return UNKNOWN;
    }
    if original.verify_resume().is_ok() {
        return "not_committed";
    }
    let Ok(mut now) = Store::open() else {
        return UNKNOWN;
    };
    if now.load_resume().is_err() {
        return UNKNOWN;
    }
    if online {
        "online_unknown"
    } else {
        "offline_unknown"
    }
}

async fn run(end: Instant, cancel: &AtomicBool) -> R<&'static str> {
    let mut original = Store::open().map_err(|_| INVALID)?;
    let pending = original.load_resume().map_err(|_| INVALID)?;
    if original.bytes().is_none() {
        return Err("profile_missing");
    }
    let t = profile(&original).map_err(|e| {
        if e == "unsupported_backend" {
            e
        } else {
            INVALID
        }
    })?;
    if !pending {
        if let Some(bytes) = original.handoff_bytes() {
            let h = Handoff::parse(bytes).map_err(|_| INVALID)?;
            if original.profile_key() != Some(&h.profile_key)
                || original.profile_sha256() != Some(h.profile_sha256)
            {
                return Err(INVALID);
            }
            return Ok("no_pending_parked");
        }
        return Ok("no_pending");
    }
    let p = Pending::parse(&original).map_err(|_| INVALID)?;
    let site = Site::open(&original)?;
    site.c.try_lock().map_err(|_| "busy")?;
    let mut s = Store::open().map_err(|_| BAD)?;
    s.load_resume().map_err(|_| BAD)?;
    original.verify_resume().map_err(|_| BAD)?;
    require(Pending::parse(&s)? == p)?;
    site.git(end).await?;
    let allowed = || Instant::now() < end && !cancel.load(Ordering::Acquire);
    match HeldExistingLock::try_lock_exclusive(&site.paths.lock_file, &t.pins.daemon_lock) {
        Ok(mut lock) => {
            let diag = lock.read_diagnostic().map_err(|_| INSUFFICIENT)?;
            if diag.instance_id == p.candidate || t.target.expected_instance == p.candidate {
                return Err("offline_progressed");
            }
            require(diag.instance_id == p.previous)?;
            let offline = || {
                site.offline(&original, p.attempt, p.candidate)
                    .is_ok_and(|(actual, _)| actual == p)
            };
            require(offline() && lock.verify_unchanged() && allowed())?;
            let discard =
                s.discard_unpromoted(|| offline() && lock.verify_unchanged() && allowed());
            if discard == Err(Failure::PublishUnknown) {
                return Err(UNKNOWN);
            }
            if discard.is_err()
                || !lock.verify_unchanged()
                || site.stopped(&s).is_err()
                || !allowed()
            {
                return Err(if lock.verify_unchanged() {
                    failure(&original, &site, false)
                } else {
                    UNKNOWN
                });
            }
            Ok("original_handoff_preserved")
        }
        Err(ExistingLockError::Busy) => {
            let auth = inspect_private_single_link_key(&site.paths.secret_file).map_err(|_| BAD)?;
            let ctrl = site.observe(&s, &p, end).await?;
            let selector = site.current(&s, &p)?;
            require(allowed() && site.published(&s, &p)? == auth)?;
            ctrl.confirm_active_reader(selector, end, || {
                site.current(&s, &p) == Ok(selector) && allowed()
            })
            .await
            .map_err(|_| "activation_unverified")?;
            site.git(end).await?;
            let valid = || {
                ctrl.verify_unchanged().is_ok()
                    && inspect_private_single_link_key(&site.paths.secret_file).as_ref()
                        == Ok(&auth)
                    && site.current(&original, &p) == Ok(selector)
                    && allowed()
            };
            require(valid())?;
            let mut phase = "";
            if let Err(reason) = complete(&mut s, &site, &p, valid, &mut phase) {
                if reason == UNKNOWN {
                    return Err(UNKNOWN);
                }
                return Err(failure(&original, &site, true));
            }
            Ok("active_verified")
        }
        Err(_) => Err(BAD),
    }
}
