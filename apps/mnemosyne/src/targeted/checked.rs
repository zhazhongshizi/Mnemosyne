//! One short-lived launcher. No background supervisor, no adoption by discovery.
use super::*;
use mnemosyne_platform::{
    paths::checked::preflight,
    process::{BackgroundChild, Launch, spawn_announcing},
};
use std::io::Read;
use tokio::sync::oneshot;
use tokio::time::{Instant as Deadline, sleep, sleep_until};

#[derive(Default)]
struct Attempt {
    child: Option<BackgroundChild>,
    announced: Option<Uuid>,
}

impl Attempt {
    fn uncertain(&self, reason: &'static str) -> Report {
        let mut report = if self.child.is_some() {
            Report::new("outcome_unknown", reason)
        } else {
            Report::unknown(reason)
        };
        report.instance_id = self.announced;
        if self.child.is_some() {
            report.next = Some(if self.announced.is_some() {
                "status_summary_expect_instance"
            } else {
                "status_summary_local_only"
            });
        }
        report
    }

    fn exited(&mut self) -> Option<Report> {
        let mut report = match self.child.as_mut()?.try_wait() {
            Ok(None) => return None,
            Ok(Some(status)) if status.code() == Some(4) => Report::unknown("lock_contention"),
            Ok(Some(_)) => Report::new("child_exited", "startup_failed"),
            Err(_) => return Some(self.uncertain("child_unobservable")),
        };
        report.instance_id = self.announced;
        Some(report)
    }
}

fn read_id(mut input: impl Read) -> Option<Uuid> {
    let mut line = [0; 37];
    input.read_exact(&mut line).ok()?;
    let id = Uuid::try_parse_ascii(&line[..36]).ok()?;
    (line[36] == b'\n' && !id.is_nil()).then_some(id)
}

fn announce(pipe: std::io::PipeReader) -> Option<oneshot::Receiver<Option<Uuid>>> {
    let (tx, rx) = oneshot::channel();
    // One bounded frame, not EOF. Never join a blocking pipe read on Tokio
    // shutdown. If cancelled, the short-lived CLI exits and closes its end.
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(read_id(pipe));
        })
        .ok()?;
    Some(rx)
}

pub(crate) async fn run(
    cli: &Cli,
    ms: u64,
    init: bool,
    previous: Option<Uuid>,
    expected: Option<Uuid>,
) -> ExitCode {
    if !(200..=30000).contains(&ms) || previous.is_some_and(|id| id.is_nil()) {
        return invalid_input(cli.json);
    }
    let deadline = Deadline::now() + Duration::from_millis(ms);
    let mut attempt = Attempt::default();
    let mut report = bounded(&mut attempt, deadline, tokio::signal::ctrl_c(), async |a| {
        start(cli, init, previous, expected, a, deadline).await
    })
    .await;
    if report.state == "not_running_observed" {
        report.state = "blocked";
    }
    report.emit(cli.json)
}

async fn bounded(
    attempt: &mut Attempt,
    deadline: Deadline,
    cancel: impl Future,
    work: impl AsyncFnOnce(&mut Attempt) -> Report,
) -> Report {
    let report = tokio::select! {
        biased;
        _ = cancel => attempt.uncertain("interrupted"),
        _ = sleep_until(deadline) => attempt.uncertain("timeout"),
        report = work(attempt) => report,
    };
    if report.state == "outcome_unknown" {
        // Best-effort reap only. A late exit cannot turn cancellation into success.
        let _ = attempt.exited();
    }
    report
}

async fn start(
    cli: &Cli,
    init: bool,
    previous: Option<Uuid>,
    expected: Option<Uuid>,
    attempt: &mut Attempt,
    deadline: Deadline,
) -> Report {
    let mut delay = 40;
    if !init && previous.is_none() {
        loop {
            if Deadline::now() >= deadline {
                return attempt.uncertain("timeout");
            }
            let mut report = observe(cli, expected, None).await;
            if Deadline::now() >= deadline {
                return attempt.uncertain("timeout");
            }
            if report.state == "running" {
                report.state = "already_running";
            }
            if expected.is_none()
                || !matches!(
                    report.reason,
                    "lock_busy_no_endpoint" | "busy" | "unreachable"
                )
            {
                return report;
            }
            backoff(&mut delay).await;
        }
    }
    let (Some(data), Some(base), CredentialBackendArg::File) =
        (&cli.data_dir, &cli.runtime_dir, cli.credential_backend)
    else {
        return Report::new(
            "invalid_arguments",
            "explicit_directories_and_file_backend_required",
        );
    };
    let key = match preflight(data, base, previous) {
        Ok(key) => key,
        Err(PlatformError::AlreadyLocked(_)) => return Report::unknown("lock_contention"),
        Err(_) => return Report::new("blocked", "preflight_failed"),
    };
    let Ok(exe) = env::current_exe() else {
        return Report::new("blocked", "executable_unavailable");
    };
    let mut args: Vec<OsString> = vec![
        "--data-dir".into(),
        data.into(),
        "--runtime-dir".into(),
        base.into(),
        "--credential-backend".into(),
        "file".into(),
        "daemon".into(),
        "--checked-child".into(),
        key.into(),
    ];
    if let Some(id) = previous {
        args.extend(["--previous".into(), id.to_string().into()]);
    }
    tokio::task::yield_now().await;
    if Deadline::now() >= deadline {
        return attempt.uncertain("timeout");
    }
    let Ok(Launch { child, reader }) = spawn_announcing(&exe, &args) else {
        return Report::new("not_started", "spawn_failed");
    };
    attempt.child = Some(child);
    if Deadline::now() >= deadline {
        return attempt.uncertain("timeout");
    }
    let Some(rx) = announce(reader) else {
        return attempt.uncertain("announcement_unavailable");
    };
    // Wake on the frame itself, even if it arrives between two backoff ticks.
    // An early EOF can briefly precede the kernel's process-exit notification.
    let id = match rx.await {
        Ok(Some(id)) if Some(id) != previous => id,
        _ => {
            if let Some(exit) = attempt.exited() {
                return exit;
            }
            backoff(&mut delay).await;
            return attempt
                .exited()
                .unwrap_or_else(|| attempt.uncertain("announcement_lost"));
        }
    };
    attempt.announced = Some(id);
    loop {
        if Deadline::now() >= deadline {
            return attempt.uncertain("timeout");
        }
        if let Some(exit) = attempt.exited() {
            return exit;
        }
        let mut report = observe(cli, Some(id), None).await;
        if Deadline::now() >= deadline {
            return attempt.uncertain("timeout");
        }
        if let Some(exit) = attempt.exited() {
            return exit;
        }
        if report.state == "running" {
            report.state = "ready";
            return report;
        }
        if !matches!(
            report.reason,
            "unreachable" | "busy" | "lock_busy_no_endpoint"
        ) {
            return attempt.uncertain(report.reason);
        }
        backoff(&mut delay).await;
    }
}

async fn backoff(ms: &mut u64) {
    sleep(Duration::from_millis(*ms)).await;
    *ms = (*ms * 2).min(320);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn cancellation_and_expiry_after_spawn_never_retry_or_claim_readiness() {
        for (cancel_ms, reason) in [(5, "interrupted"), (500, "timeout")] {
            let mut attempt = Attempt::default();
            let mut calls = 0;
            let id = Uuid::new_v4();
            let deadline = Deadline::now() + Duration::from_millis(200);
            let report = bounded(
                &mut attempt,
                deadline,
                sleep(Duration::from_millis(cancel_ms)),
                async |a| {
                    calls += 1;
                    let launch = spawn_announcing(
                        &env::current_exe().unwrap(),
                        &["--exact".into(), "no_tests".into()],
                    )
                    .unwrap();
                    a.child = Some(launch.child);
                    a.announced = Some(id);
                    std::future::pending().await
                },
            )
            .await;
            assert_eq!(calls, 1);
            assert_eq!(report.state, "outcome_unknown");
            assert_eq!(report.reason, reason);
            assert_eq!(report.instance_id, Some(id));
            assert_eq!(report.next, Some("status_summary_expect_instance"));
            let end = Instant::now() + Duration::from_secs(5);
            let exit = loop {
                if let Some(report) = attempt.exited() {
                    break report;
                }
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(20));
            };
            assert_eq!(exit.state, "child_exited");
            assert_eq!(exit.instance_id, Some(id));
            assert_eq!(exit.exit(), ExitCode::FAILURE);
        }
    }

    #[test]
    fn announcement_is_a_single_bounded_frame() {
        let id = Uuid::new_v4();
        assert_eq!(read_id(format!("{id}\n").as_bytes()), Some(id));
        for bad in [
            id.to_string(),
            format!("{id}x"),
            format!("{}\n", Uuid::nil()),
            "x".repeat(8192),
        ] {
            assert_eq!(read_id(bad.as_bytes()), None);
        }
    }
}
