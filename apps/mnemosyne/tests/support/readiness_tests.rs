use super::*;
use crate::{TempDirGuard, await_daemon_exit};

#[test]
fn exit_before_probe_reports_status_without_raw_stderr() {
    let temp = TempDirGuard::new("invalid-config");
    let mut child = StdChildGuard(Some(
        cli_command(&temp.0, None, None, &["daemon", "--max-connections", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    assert_eq!(await_daemon_exit(&mut child).unwrap().code(), Some(2));
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        await_ready(&mut child, &temp.0, None)
    }))
    .unwrap_err();
    let message = failure.downcast_ref::<String>().unwrap();
    assert!(message.contains("daemon_code=Some(2)"));
    assert!(message.contains("probes=0"));
    assert!(!message.contains("startup failed:"));
}

use crate::{foreground_daemon, run_cli_json};
use std::io::Write;

// Re-enter only this test in a child. EOF on the parent's control pipe
// releases the synthetic daemon, without a timing assumption about startup.
#[test]
fn child_fixture() {
    match std::env::var("MNEMOSYNE_READINESS_FIXTURE").as_deref() {
        Ok("daemon") => {
            let _ = std::io::stdin().read_exact(&mut [0]);
            eprintln!("protected DACL /private/path Authorization: Bearer fake-secret");
            std::process::exit(3);
        }
        Ok("park") => {
            // Signal startup independently of stdin, then outlive the assertion window.
            std::io::stdout()
                .write_all(&vec![b'x'; LIMIT as usize + 1])
                .unwrap();
            std::io::stdout().flush().unwrap();
            thread::sleep(BUDGET * 3);
        }
        Ok("flood") => {
            let bytes = vec![b'x'; LIMIT as usize * 4];
            std::io::stdout().write_all(&bytes).unwrap();
            std::io::stderr().write_all(&bytes).unwrap();
            std::process::exit(7);
        }
        _ => {}
    }
}

fn fixture(mode: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "readiness::tests::child_fixture", "--nocapture"])
        .env("MNEMOSYNE_READINESS_FIXTURE", mode);
    cmd
}

fn synthetic() -> StdChildGuard {
    StdChildGuard(Some(
        fixture("daemon")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ))
}

fn published() -> Receiver<Uuid> {
    let (tx, rx) = mpsc::channel();
    tx.send(Uuid::new_v4()).unwrap();
    rx
}

#[test]
fn exit_during_failed_probe_wins_and_diagnostics_are_allowlisted() {
    let mut child = synthetic();
    let daemon = child.0.as_mut().unwrap();
    let stderr = capture(daemon.stderr.take().unwrap());
    let start = Instant::now();
    let message = wait(
        daemon,
        published(),
        stderr,
        start,
        start + BUDGET,
        |daemon, id, _| {
            drop(daemon.stdin.take());
            assert_eq!(daemon.wait().unwrap().code(), Some(3));
            decode(
                Some(6),
                br#"{"state":"stopped","detail":"fake-secret"}"#,
                b"",
                id,
            )
        },
    )
    .unwrap_err();
    for field in [
        "daemon_code=Some(3)",
        "daemon_error=protected_acl",
        "probes=1",
        "cli_code=Some(6)",
        "last_error=stopped",
    ] {
        assert!(message.contains(field));
    }
    for secret in ["Authorization", "fake-secret", "/private/path", "timeout"] {
        assert!(!message.contains(secret));
    }
    assert!(message.len() < 512);
}

#[test]
fn live_daemon_keeps_last_failure_until_deadline() {
    let mut child = synthetic();
    let daemon = child.0.as_mut().unwrap();
    let stderr = capture(daemon.stderr.take().unwrap());
    let start = Instant::now();
    let deadline = start + Duration::from_millis(150);
    let message = wait(
        daemon,
        published(),
        stderr,
        start,
        deadline,
        |_, id, end| {
            assert_eq!(end, deadline);
            decode(
                Some(1),
                b"",
                b"daemon HTTP 401 (UNAUTHENTICATED): fake-secret",
                id,
            )
        },
    )
    .unwrap_err();
    assert!(Instant::now() >= deadline);
    for field in [
        "alive at readiness timeout",
        "waited_ms=",
        "probes=",
        "last_probe_ms=",
        "cli_code=Some(1)",
        "last_error=unauthenticated",
    ] {
        assert!(message.contains(field));
    }
    assert!(!message.contains("fake-secret"));
}

#[test]
fn both_probe_pipes_drain_beyond_retention_limit() {
    let mut child = synthetic();
    let result = probe(
        child.0.as_mut().unwrap(),
        &mut fixture("flood"),
        Uuid::new_v4(),
        Instant::now() + BUDGET,
    );
    assert_eq!(result.code, Some(7));
    assert_eq!(result.error, "protocol");
}

#[test]
fn publication_requires_real_authenticated_status_for_same_instance() {
    let temp = TempDirGuard::new("ready-auth");
    let dir = temp.0.join("data");
    let paths = crate::resolve_and_prepare_paths(Some(&dir), None).unwrap();
    assert!(!paths.endpoint_file.exists());
    let mut child = foreground_daemon(&dir, None);
    let id = await_ready(&mut child, &dir, None);
    let daemon = child.0.as_mut().unwrap();
    assert_eq!(
        mnemosyne_platform::read_endpoint_checked(&paths)
            .unwrap()
            .instance_id,
        id
    );
    let status = || cli_command(&dir, None, None, &["status"]);
    let wrong = probe(
        daemon,
        &mut status(),
        Uuid::new_v4(),
        Instant::now() + BUDGET,
    );
    assert_eq!(wrong.error, "invalid_status_or_instance");
    assert!(wrong.ready.is_none());

    // A synthetic replacement credential must be rejected even with a valid endpoint.
    let secret = std::fs::read(&paths.secret_file).unwrap();
    let other = mnemosyne_platform::SecretToken::generate().unwrap();
    crate::write_private_file_atomic(&paths.secret_file, other.as_hex_str().as_bytes()).unwrap();
    let denied = probe(daemon, &mut status(), id, Instant::now() + BUDGET);
    assert_eq!(denied.error, "unauthenticated");
    assert!(denied.ready.is_none());
    crate::write_private_file_atomic(&paths.secret_file, &secret).unwrap();
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut child).unwrap().success());
}

#[test]
fn blocked_real_status_is_terminated_and_closes_connection_at_deadline() {
    let temp = TempDirGuard::new("blocked-status");
    let dir = temp.0.join("data");
    let mut child = foreground_daemon(&dir, None);
    let id = await_ready(&mut child, &dir, None);
    let paths = crate::resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let mut endpoint = mnemosyne_platform::read_endpoint_checked(&paths).unwrap();
    let original = endpoint.http_addr;
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    endpoint.http_addr = listener.local_addr().unwrap();
    crate::write_endpoint_atomic(&paths, &endpoint).unwrap();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(2);
    thread::scope(|scope| {
        let task = scope.spawn(|| {
            probe(
                child.0.as_mut().unwrap(),
                &mut cli_command(&dir, None, None, &["status"]),
                id,
                deadline,
            )
        });
        listener.set_nonblocking(true).unwrap();
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(POLL)
                }
                Err(e) => panic!("status did not connect: {:?}", e.kind()),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(BUDGET)).unwrap();
        let mut prefix = [0; 4];
        socket.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix, b"GET ");
        let result = task.join().unwrap();
        assert_eq!(result.error, "probe_timeout");
        assert!(Instant::now() >= deadline && start.elapsed() < BUDGET);
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        match std::io::copy(&mut socket, &mut std::io::sink()) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            Err(e) => panic!("probe connection not closed: {:?}", e.kind()),
        }
    });
    endpoint.http_addr = original;
    crate::write_endpoint_atomic(&paths, &endpoint).unwrap();
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut child).unwrap().success());
}

#[test]
fn guard_terminates_blocked_child_on_unwind() {
    let mut child = StdChildGuard(Some(
        fixture("park")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let started = capture(child.0.as_mut().unwrap().stdout.take().unwrap());
    assert_eq!(
        started.recv_timeout(BUDGET).unwrap().len(),
        LIMIT as usize + 1
    );
    assert!(child.0.as_mut().unwrap().try_wait().unwrap().is_none());
    let stderr = capture(child.0.as_mut().unwrap().stderr.take().unwrap());
    let deadline = Instant::now() + BUDGET;
    let failure = std::panic::catch_unwind(move || {
        let _owned = child;
        panic!("synthetic probe panic");
    });
    assert!(failure.is_err());
    assert!(
        stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    );
    assert!(Instant::now() < deadline, "guard waited for natural exit");
}

#[test]
fn truncated_success_cannot_hide_invalid_trailing_output() {
    let id = Uuid::new_v4();
    let mut bytes = serde_json::to_vec(&serde_json::json!({
        "state": "running", "status": {"instance_id": id}
    }))
    .unwrap();
    bytes.resize(LIMIT as usize, b' ');
    assert_eq!(decode(Some(0), &bytes, b"", id).ready, Some(id));
    bytes.extend_from_slice(b" !invalid");
    let prefix = capture(std::io::Cursor::new(bytes))
        .recv_timeout(BUDGET)
        .unwrap();
    assert_eq!(prefix.len(), LIMIT as usize + 1);
    let result = decode(Some(0), &prefix, b"", id);
    assert!(result.ready.is_none());
    assert_eq!(result.error, "oversized_status");
}
