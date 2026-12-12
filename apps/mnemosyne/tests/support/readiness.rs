use std::{
    io::{BufReader, Read},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use uuid::Uuid;

use super::{StdChildGuard, cli_command};

const BUDGET: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const LIMIT: u64 = 64 * 1024;

// Both commands are leaves. Drain concurrently, retaining only a bounded prefix.
// Never wait for a pipe EOF (or join a reader) past the shared deadline.
fn capture(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if pipe
            .by_ref()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .is_ok()
        {
            let _ = tx.send(bytes);
        }
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    });
    rx
}

// The foreground CLI prints one JSON object after atomic publication, then
// stays alive. Decode one value without waiting for EOF. This is only a hint
// to launch the authenticated CLI, never sufficient for success.
fn announcement(child: &mut Child) -> Receiver<Uuid> {
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut pipe = BufReader::new(stdout);
        let mut values =
            serde_json::Deserializer::from_reader(pipe.by_ref().take(LIMIT)).into_iter::<Value>();
        if let Some(Ok(value)) = values.next()
            && let Ok(id) = serde_json::from_value(value["instance_id"].clone())
        {
            let _ = tx.send(id);
        }
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    });
    rx
}

fn class(code: Option<i32>, stderr: &[u8]) -> &'static str {
    let detail = String::from_utf8_lossy(stderr);
    if detail.contains("protected DACL") {
        return "protected_acl";
    }
    if detail.contains("daemon HTTP 401 ") {
        return "unauthenticated";
    }
    if detail.contains("daemon HTTP 403 ") {
        return "forbidden";
    }
    match code {
        Some(1) => "command_failed",
        Some(2) => "invalid_argument",
        Some(3) => "permission",
        Some(4) => "locked",
        Some(5) => "credential_missing",
        Some(6) => "endpoint_unavailable",
        Some(7) => "protocol",
        _ => "unexpected_exit",
    }
}

#[derive(Default)]
struct Probe {
    code: Option<i32>,
    error: &'static str,
    ready: Option<Uuid>,
}

fn decode(code: Option<i32>, stdout: &[u8], stderr: &[u8], expected: Uuid) -> Probe {
    // LIMIT + 1 marks truncation. A valid JSON prefix can conceal an invalid tail.
    if code == Some(0) && stdout.len() as u64 > LIMIT {
        return Probe {
            code,
            error: "oversized_status",
            ready: None,
        };
    }
    let body = serde_json::from_slice::<Value>(stdout).unwrap_or_default();
    let error = match (code, body["state"].as_str()) {
        (Some(0), Some("running")) if body["status"]["instance_id"] == expected.to_string() => {
            return Probe {
                code,
                ready: Some(expected),
                error: "none",
            };
        }
        (Some(0), _) => "invalid_status_or_instance",
        (Some(6), Some("stopped")) => "stopped",
        (Some(6), Some("stale_endpoint")) => "stale_endpoint",
        _ => class(code, stderr),
    };
    Probe {
        code,
        error,
        ready: None,
    }
}

fn probe(daemon: &mut Child, command: &mut Command, expected: Uuid, deadline: Instant) -> Probe {
    let mut result = Probe {
        error: "probe_timeout",
        ..Probe::default()
    };
    if Instant::now() >= deadline {
        return result;
    }
    let Ok(child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        result.error = "spawn_failed";
        return result;
    };
    let mut guard = StdChildGuard(Some(child));
    let child = guard.0.as_mut().unwrap();
    let stdout = capture(child.stdout.take().unwrap());
    let stderr = capture(child.stderr.take().unwrap());
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            result.code = status.code();
            break;
        }
        if daemon.try_wait().unwrap().is_some() {
            result.error = "daemon_exited_during_probe";
            return result;
        }
        if Instant::now() >= deadline {
            return result;
        }
        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
    let receive =
        |rx: Receiver<Vec<u8>>| rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    match (receive(stdout), receive(stderr)) {
        (Ok(out), Ok(err)) => decode(result.code, &out, &err, expected),
        _ => result,
    }
}

fn wait(
    daemon: &mut Child,
    published: Receiver<Uuid>,
    stderr: Receiver<Vec<u8>>,
    start: Instant,
    deadline: Instant,
    mut check: impl FnMut(&mut Child, Uuid, Instant) -> Probe,
) -> Result<Uuid, String> {
    let mut expected = None;
    let mut probes = 0;
    let mut elapsed = Duration::ZERO;
    let mut last = Probe {
        error: "awaiting_publication",
        ..Probe::default()
    };
    loop {
        let exit = daemon.try_wait().unwrap();
        if exit.is_some() || Instant::now() >= deadline {
            // Sample again at the timeout boundary, including after probe cleanup.
            let status = exit.or_else(|| daemon.try_wait().unwrap());
            let state = match status {
                Some(s) => {
                    let err = stderr
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_default();
                    format!(
                        "exited before readiness ({s}) daemon_code={:?} daemon_error={}",
                        s.code(),
                        class(s.code(), &err)
                    )
                }
                None => "alive at readiness timeout".to_owned(),
            };
            return Err(format!(
                "foreground Daemon {state} waited_ms={} probes={probes} last_probe_ms={} cli_code={:?} last_error={}",
                start.elapsed().as_millis(),
                elapsed.as_millis(),
                last.code,
                last.error
            ));
        }
        if expected.is_none() {
            expected = published.try_recv().ok();
        }
        if let Some(id) = expected {
            let began = Instant::now();
            probes += 1;
            last = check(daemon, id, deadline);
            elapsed = began.elapsed();
            if daemon.try_wait().unwrap().is_some() {
                continue;
            }
            if let Some(id) = last.ready
                && Instant::now() < deadline
            {
                return Ok(id);
            }
        }
        thread::sleep(
            Duration::from_millis(25).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

pub(super) fn await_ready(
    child: &mut StdChildGuard,
    dir: &Path,
    runtime_base: Option<&Path>,
) -> Uuid {
    let start = Instant::now();
    let daemon = child.0.as_mut().unwrap();
    let published = announcement(daemon);
    let stderr = capture(daemon.stderr.take().unwrap());
    wait(
        daemon,
        published,
        stderr,
        start,
        start + BUDGET,
        |daemon, id, deadline| {
            probe(
                daemon,
                &mut cli_command(dir, runtime_base, None, &["status"]),
                id,
                deadline,
            )
        },
    )
    .unwrap_or_else(|message| panic!("{message}"))
}

#[path = "readiness_tests.rs"]
mod tests;
