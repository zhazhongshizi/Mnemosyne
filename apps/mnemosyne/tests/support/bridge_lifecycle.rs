//! C batch: use a synthetic loopback peer to control the precise dispatch boundary.
//! Only the held-pipe subprocess test waits for a real one-second timer.
use super::*;
use mnemosyne_protocol::DAEMON_INSTANCE_HEADER;
use tokio::{
    io::{DuplexStream, Lines},
    net::TcpStream,
    time::{advance, pause, resume, timeout},
};

const WAIT: Duration = Duration::from_secs(5);

struct Peer {
    _dir: TempDirGuard,
    listener: TcpListener,
    ep: EndpointMetadata,
    config: StdioBridgeConfig,
}

struct Bridge {
    input: DuplexStream,
    lines: Lines<BufReader<DuplexStream>>,
    task: tokio::task::JoinHandle<Result<(), mnemosyne_bridge::BridgeError>>,
}

impl Bridge {
    async fn send(&mut self, method: &str, id: Option<u32>) {
        let mut frame = json!({"jsonrpc":"2.0","method":method});
        if let Some(id) = id {
            frame["id"] = id.into();
        }
        self.input
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn reply(&mut self, id: u32) -> Value {
        let line = timeout(WAIT, self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        reply
    }

    async fn stopped(&mut self, reason: &str) {
        let result = timeout(WAIT, &mut self.task)
            .await
            .expect("bridge exit")
            .unwrap();
        if reason.is_empty() {
            result.unwrap();
        } else {
            assert!(result.unwrap_err().to_string().contains(reason));
        }
        assert_eq!(self.lines.next_line().await.unwrap(), None);
    }
}

impl Peer {
    async fn new() -> Self {
        let dir = TempDirGuard::new("lifecycle");
        let paths = resolve_and_prepare_paths(Some(&dir.0.join("data")), None).unwrap();
        let policy = CredentialPolicy::ProtectedFileOnly;
        let (_, backend) = CredentialManager::new(&paths, policy)
            .initialize_or_rotate(true)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ep = EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id: Uuid::new_v4(),
            data_dir_id: paths.data_dir_id.clone(),
            pid: std::process::id(),
            http_addr: listener.local_addr().unwrap(),
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: 1,
            credential_backend: backend,
            credential_generation: 1,
            credential_revoked: false,
        };
        write_endpoint_atomic(&paths, &ep).unwrap();
        Self {
            _dir: dir,
            listener,
            ep,
            config: StdioBridgeConfig::admin_probe(paths, policy),
        }
    }

    fn start(&self, capacity: usize) -> Bridge {
        let (input, reader) = tokio::io::duplex(8192);
        let (writer, output) = tokio::io::duplex(capacity);
        let task = tokio::spawn(run_stdio_bridge_io(reader, writer, self.config.clone()));
        Bridge {
            input,
            lines: BufReader::new(output).lines(),
            task,
        }
    }

    // Wait for the entire frame, not just socket acceptance.
    async fn received(&self, method: &str, id: Option<u32>) -> TcpStream {
        timeout(WAIT, async {
            let mut stream = BufReader::new(self.listener.accept().await.unwrap().0);
            let mut size = None;
            let mut bound = false;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        size = Some(value.trim().parse::<usize>().unwrap());
                    }
                    if key.eq_ignore_ascii_case(DAEMON_INSTANCE_HEADER) {
                        bound = value.trim() == self.ep.instance_id.to_string();
                    }
                }
            }
            assert!(bound);
            let mut body = vec![0; size.unwrap()];
            stream.read_exact(&mut body).await.unwrap();
            let frame: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(frame["method"], method);
            assert_eq!(frame["id"], json!(id));
            stream.into_inner()
        })
        .await
        .expect("expected HTTP frame")
    }

    async fn respond(&self, mut stream: TcpStream, status: u16, marked: bool, body: Value) {
        let marker = if marked {
            format!("{}: {}\r\n", DAEMON_INSTANCE_HEADER, self.ep.instance_id)
        } else {
            String::new()
        };
        let body = body.to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status} Test\r\n{marker}Content-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    }

    async fn ok(&self, stream: TcpStream, id: u32) {
        self.respond(
            stream,
            200,
            false,
            json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-11-25"}}),
        )
        .await;
    }
}

async fn advance_while_busy(millis: u64) {
    pause();
    advance(Duration::from_millis(millis)).await;
    tokio::task::yield_now().await;
    resume();
}

#[tokio::test]
async fn idle_survives_concurrent_notification_ping_and_flush_then_resets() {
    let mut peer = Peer::new().await;
    peer.config.idle_timeout = Some(Duration::from_secs(1));
    let mut b = peer.start(1);
    b.send("notifications/initialized", None).await;
    let notify = peer.received("notifications/initialized", None).await;
    advance_while_busy(1500).await;
    assert!(!b.task.is_finished());
    b.send("ping", Some(1)).await;
    let ping = peer.received("ping", Some(1)).await;
    peer.respond(notify, 202, false, Value::Null).await;
    advance_while_busy(1500).await;
    peer.ok(ping, 1).await;
    // The writer has started, but a one-byte pipe cannot yet flush the reply.
    let mut first = [0];
    timeout(WAIT, b.lines.get_mut().read_exact(&mut first))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, [b'{']);
    advance_while_busy(1200).await;
    let rest = timeout(WAIT, b.lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let reply: Value = serde_json::from_str(&format!("{{{rest}")).unwrap();
    assert_eq!(reply["id"], 1);
    tokio::task::yield_now().await;
    advance_while_busy(600).await;
    assert!(!b.task.is_finished());
    b.send("ping", Some(2)).await;
    let ping = peer.received("ping", Some(2)).await;
    peer.ok(ping, 2).await;
    b.reply(2).await;
    tokio::task::yield_now().await;
    advance_while_busy(600).await;
    assert!(!b.task.is_finished());
    // Invalid frames are answered but are not keepalives. A partial frame
    // cannot hold the bridge while the sender keeps stdin open either.
    b.input.write_all(b" \n{}\n{\n{").await.unwrap();
    for expected in [-32600, -32700] {
        let line = timeout(WAIT, b.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let invalid: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(invalid["error"]["code"], expected);
    }
    advance_while_busy(500).await;
    assert!(b.task.is_finished());
    b.stopped("").await;
}

#[tokio::test]
async fn runtime_closes_dispatched_and_handshake_queued_work_without_replay() {
    let mut peer = Peer::new().await;
    peer.config.max_runtime = Some(Duration::from_secs(4));
    let mut b = peer.start(4096);
    b.send("tools/call", Some(1)).await;
    let mut sent = peer.received("tools/call", Some(1)).await;
    b.send("initialize", Some(2)).await;
    let mut init = peer.received("initialize", Some(2)).await;
    b.send("tools/call", Some(3)).await;
    // A duplicate-ID error proves the queued request was already admitted.
    b.send("tools/call", Some(3)).await;
    assert!(
        b.lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("already in use")
    );
    advance_while_busy(4100).await;
    b.stopped("runtime deadline").await;
    for stream in [&mut sent, &mut init] {
        let mut tail = Vec::new();
        let result = timeout(WAIT, stream.read_to_end(&mut tail)).await.unwrap();
        assert!(
            result.is_ok() || result.unwrap_err().kind() == std::io::ErrorKind::ConnectionReset
        );
        assert!(tail.is_empty());
    }
    assert!(
        timeout(Duration::from_millis(50), peer.listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn deadline_drains_queued_frames_under_one_budget() {
    let mut peer = Peer::new().await;
    peer.config.max_runtime = Some(Duration::from_secs(1));
    let mut b = peer.start(1);
    b.send("ping", Some(1)).await;
    peer.ok(peer.received("ping", Some(1)).await, 1).await;
    let mut first = [0];
    timeout(WAIT, b.lines.get_mut().read_exact(&mut first))
        .await
        .unwrap()
        .unwrap();
    b.input.write_all(b"{\n").await.unwrap();
    tokio::task::yield_now().await;
    advance_while_busy(1100).await;
    let rest = b.lines.next_line().await.unwrap().unwrap();
    assert_eq!(first, [b'{']);
    assert_eq!(
        serde_json::from_str::<Value>(&format!("{{{rest}")).unwrap()["id"],
        1
    );
    assert!(
        b.lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("INVALID_ARGUMENT")
    );
    b.stopped("runtime deadline").await;
}

#[tokio::test]
async fn tagged_401_reloads_once_then_only_exits_on_explicit_opt_in() {
    for exit in [false, true] {
        let mut peer = Peer::new().await;
        peer.config.exit_on_auth_failure = exit;
        let mut b = peer.start(4096);
        b.send("tools/call", Some(1)).await;
        for _ in 0..2 {
            let call = peer.received("tools/call", Some(1)).await;
            peer.respond(call, 401, true, Value::Null).await;
        }
        assert!(b.reply(1).await.to_string().contains("UNAUTHENTICATED"));
        if exit {
            b.stopped("UNAUTHENTICATED").await;
        } else {
            b.send("ping", Some(2)).await;
            peer.ok(peer.received("ping", Some(2)).await, 2).await;
            b.reply(2).await;
            b.input.shutdown().await.unwrap();
            b.stopped("").await;
        }
    }
}

#[tokio::test]
async fn stale_rejection_and_non_terminal_failures_do_not_kill_a_renewed_link() {
    let mut peer = Peer::new().await;
    peer.config.exit_on_auth_failure = true;
    let mut b = peer.start(4096);
    for (id, status) in [(1, 401), (2, 403), (3, 409), (4, 503)] {
        b.send("tools/call", Some(id)).await;
        let call = peer.received("tools/call", Some(id)).await;
        peer.respond(call, status, false, Value::Null).await;
        let error = b.reply(id).await;
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains(&status.to_string())
        );
    }
    b.send("tools/call", Some(5)).await;
    let first = peer.received("tools/call", Some(5)).await;
    peer.respond(first, 401, true, Value::Null).await;
    let stale = peer.received("tools/call", Some(5)).await;
    b.send("ping", Some(6)).await;
    let renew = peer.received("ping", Some(6)).await;
    peer.respond(renew, 401, true, Value::Null).await;
    peer.ok(peer.received("ping", Some(6)).await, 6).await;
    b.reply(6).await;
    peer.respond(stale, 401, true, Value::Null).await;
    assert!(b.reply(5).await.to_string().contains("UNAUTHENTICATED"));
    b.send("ping", Some(7)).await;
    peer.ok(peer.received("ping", Some(7)).await, 7).await;
    b.reply(7).await;
    b.input.shutdown().await.unwrap();
    b.stopped("").await;
}

#[tokio::test]
async fn restarted_handshake_shares_one_auth_retry_with_its_notification() {
    let mut peer = Peer::new().await;
    peer.config.exit_on_auth_failure = true;
    let mut b = peer.start(4096);
    b.send("initialize", Some(1)).await;
    peer.ok(peer.received("initialize", Some(1)).await, 1).await;
    b.reply(1).await;
    b.send("ping", Some(2)).await;
    let ping = peer.received("ping", Some(2)).await;
    peer.respond(ping, 409, false, Value::Null).await;
    b.reply(2).await;
    fs::remove_file(&peer.config.paths.endpoint_file).unwrap();
    peer.ep.instance_id = Uuid::new_v4();
    write_endpoint_atomic(&peer.config.paths, &peer.ep).unwrap();
    b.send("notifications/initialized", None).await;
    let init = peer.received("initialize", Some(1)).await;
    peer.respond(init, 401, true, Value::Null).await;
    peer.ok(peer.received("initialize", Some(1)).await, 1).await;
    let notification = peer.received("notifications/initialized", None).await;
    peer.respond(notification, 401, true, Value::Null).await;
    b.stopped("UNAUTHENTICATED").await;
}

#[tokio::test]
async fn real_mcp_process_exits_with_stdin_still_held_and_rejects_bad_limits() {
    let dir = TempDirGuard::new("held-input");
    let base = dir.0.join("d");
    for flag in ["--idle-timeout-secs", "--max-runtime-secs"] {
        for value in ["0", "86401"] {
            let result = cli_command(&base, None, None, &["mcp", "--admin-probe", flag, value])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(2));
            assert!(result.stdout.is_empty());
        }
        let mut child = TokioCommand::from(cli_command(
            &base,
            None,
            None,
            &["mcp", "--admin-probe", flag, "1"],
        ))
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(b"{").await.unwrap();
        let result = timeout(WAIT, child.wait_with_output())
            .await
            .expect("child must not wait for EOF")
            .unwrap();
        assert!(result.stdout.is_empty());
        if flag == "--idle-timeout-secs" {
            assert!(result.status.success() && result.stderr.is_empty());
        } else {
            assert_eq!(result.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&result.stderr).contains("runtime deadline"));
        }
        drop(input);
    }
}

#[tokio::test]
async fn runtime_is_not_extended_by_continuous_input_or_preconnect_backoff() {
    let mut peer = Peer::new().await;
    peer.config.max_runtime = Some(Duration::from_secs(3));
    peer.config.base_backoff = Duration::from_secs(30);
    // No listener and hence no actual dispatch. A duplicate proves admission.
    drop(peer.listener);
    let (mut input, reader) = tokio::io::duplex(8192);
    let (writer, output) = tokio::io::duplex(8192);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, peer.config));
    input
        .write_all(&b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n".repeat(2))
        .await
        .unwrap();
    let mut lines = BufReader::new(output).lines();
    assert!(
        lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("already in use")
    );
    let feed = tokio::spawn(async move {
        let spaces = [b'\n'; 4096];
        while input.write_all(&spaces).await.is_ok() {
            tokio::task::yield_now().await;
        }
    });
    tokio::task::yield_now().await;
    advance_while_busy(3100).await;
    let err = timeout(WAIT, task).await.unwrap().unwrap().unwrap_err();
    assert!(err.to_string().contains("runtime deadline"));
    timeout(WAIT, feed).await.unwrap().unwrap();
    assert!(lines.next_line().await.unwrap().is_none());
}

#[tokio::test]
async fn runtime_bounds_a_stalled_stdout_even_with_auth_shutdown_enabled() {
    let mut peer = Peer::new().await;
    peer.config.max_runtime = Some(Duration::from_secs(1));
    peer.config.exit_on_auth_failure = true;
    let mut b = peer.start(1);
    b.send("ping", Some(1)).await;
    peer.ok(peer.received("ping", Some(1)).await, 1).await;
    let mut first = [0];
    timeout(WAIT, b.lines.get_mut().read_exact(&mut first))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, [b'{']);
    advance_while_busy(1100).await;
    assert!(!b.task.is_finished());
    advance_while_busy(2200).await;
    let err = timeout(WAIT, b.task).await.unwrap().unwrap().unwrap_err();
    assert!(err.to_string().contains("runtime deadline"));
}

#[tokio::test]
async fn tagged_rejections_across_instances_exhaust_one_frame_not_the_bridge() {
    let mut peer = Peer::new().await;
    peer.config.exit_on_auth_failure = true;
    let mut b = peer.start(4096);
    b.send("tools/call", Some(10)).await;
    let first = peer.received("tools/call", Some(10)).await;
    // Switch discovery before allowing the first instance's response through.
    let mut next = peer.ep.clone();
    next.instance_id = Uuid::new_v4();
    fs::remove_file(&peer.config.paths.endpoint_file).unwrap();
    write_endpoint_atomic(&peer.config.paths, &next).unwrap();
    peer.respond(first, 401, true, Value::Null).await;
    peer.ep = next;
    let second = peer.received("tools/call", Some(10)).await;
    peer.respond(second, 401, true, Value::Null).await;
    assert!(b.reply(10).await.to_string().contains("UNAUTHENTICATED"));
    // No third send of id 10, nor any permanent-auth decision for this new link.
    b.send("ping", Some(11)).await;
    peer.ok(peer.received("ping", Some(11)).await, 11).await;
    b.reply(11).await;
    b.input.shutdown().await.unwrap();
    b.stopped("").await;
}
