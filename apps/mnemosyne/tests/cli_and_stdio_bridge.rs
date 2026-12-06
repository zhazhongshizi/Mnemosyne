use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use mnemosyne_bridge::{StdioBridgeConfig, run_stdio_bridge_io};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, ensure_private_dir, resolve_and_prepare_paths,
    write_endpoint_atomic,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH, ENDPOINT_SCHEMA_VERSION,
    EndpointMetadata,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command as TokioCommand,
};
use uuid::Uuid;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mnemosyne"))
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let p = env::temp_dir().join(format!("mnemosyne-cli-{label}-{}", Uuid::new_v4()));
        ensure_private_dir(&p).expect("create temp dir");
        Self(p)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for i in 0..5_u64 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(15 * (i + 1)));
        }
    }
}

struct StdChildGuard(Option<Child>);
impl Drop for StdChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn run_cli_json(data_dir: &Path, args: &[&str]) -> (i32, Value) {
    run_cli_args(data_dir, None, None, args)
}

fn run_cli_args(
    data_dir: &Path,
    runtime_base: Option<&Path>,
    token: Option<&str>,
    args: &[&str],
) -> (i32, Value) {
    let mut cmd = Command::new(bin_path());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .arg("--credential-backend")
        .arg("file")
        .arg("--json")
        .args(args);
    if let Some(runtime_base) = runtime_base {
        cmd.arg("--runtime-dir").arg(runtime_base);
    }
    if let Some(token) = token {
        cmd.env(mnemosyne_platform::ENV_AUTH_TOKEN_VAR, token);
    } else {
        cmd.env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
    }
    let out = cmd.output().expect("run mnemosyne cli");
    let code = out.status.code().unwrap_or(-1);
    let parsed = serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null);
    (code, parsed)
}

#[test]
fn cli_concurrent_startup_race_forcible_kill_stale_endpoint_and_recovery() {
    let temp = TempDirGuard::new("start-race");
    let data_dir = temp.0.join("shared_data");
    let neighbor_dir = temp.0.join("neighbor_data");
    let runtime_base = temp.0.join("shared_runtime");
    ensure_private_dir(&runtime_base).unwrap();
    let run = |args: &[&str]| run_cli_args(&data_dir, Some(&runtime_base), None, args);
    let neighbor = |args: &[&str]| run_cli_args(&neighbor_dir, Some(&runtime_base), None, args);

    // 1. Fire 4 concurrent `mnemosyne start` processes racing on the same data_dir
    let mut racers = Vec::new();
    for _ in 0..4 {
        let d = data_dir.clone();
        let base = runtime_base.clone();
        racers.push(thread::spawn(move || {
            run_cli_args(&d, Some(&base), None, &["start"])
        }));
    }
    let mut observed_instances = Vec::new();
    for r in racers {
        let (code, body) = r.join().expect("join racer");
        assert_eq!(code, 0, "concurrent mnemosyne start must succeed: {body}");
        let inst = body["status"]["instance_id"]
            .as_str()
            .expect("instance_id present")
            .to_owned();
        observed_instances.push(inst);
    }
    let winner_id = observed_instances[0].clone();
    for inst in &observed_instances {
        assert_eq!(
            inst, &winner_id,
            "all concurrent start callers must converge on the single lock-winning daemon"
        );
    }

    // 2. Doctor reports healthy private directories & running daemon
    let (doc_code, doc_body) = run(&["doctor"]);
    assert_eq!(doc_code, 0);
    assert_eq!(doc_body["data_dir_private"], Value::Bool(true));
    assert_eq!(doc_body["runtime_dir_private"], Value::Bool(true));
    assert_eq!(
        doc_body["daemon_state"],
        Value::String("running".to_owned())
    );

    // 3. Stop cleanly, then spawn foreground `daemon` directly so we can forcibly kill it (`SIGKILL`/`TerminateProcess`)
    let (stop_code, _) = run(&["stop"]);
    assert_eq!(stop_code, 0);
    let (neighbor_code, neighbor_before) = neighbor(&["start"]);
    assert_eq!(neighbor_code, 0);
    let neighbor_instance = neighbor_before["status"]["instance_id"].clone();

    let child = Command::new(bin_path())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--runtime-dir")
        .arg(&runtime_base)
        .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
        .arg("--credential-backend")
        .arg("file")
        .arg("--json")
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn foreground daemon");
    let mut fg_guard = StdChildGuard(Some(child));

    // Wait until status is running
    let mut killed_instance_id = String::new();
    for _ in 0..100 {
        if let Some(c) = fg_guard.0.as_mut()
            && let Ok(Some(exit_status)) = c.try_wait()
        {
            let mut err_buf = String::new();
            if let Some(mut stderr) = c.stderr.take() {
                use std::io::Read;
                let _ = stderr.read_to_string(&mut err_buf);
            }
            panic!(
                "foreground daemon exited prematurely with status {exit_status}; stderr: {err_buf}"
            );
        }
        let (c, b) = run(&["status"]);
        if c == 0 {
            killed_instance_id = b["status"]["instance_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !killed_instance_id.is_empty(),
        "foreground daemon did not become ready"
    );

    // Forcibly kill daemon so `endpoint.json` remains stale on disk and OS kernel releases `daemon.lock`
    let mut victim = fg_guard.0.take().expect("take daemon child");
    victim.kill().expect("forcibly kill daemon");
    let _ = victim.wait();

    // `status` must detect `stale_endpoint`
    let (stale_code, stale_body) = run(&["status"]);
    assert_ne!(stale_code, 0);
    assert_eq!(
        stale_body["state"],
        Value::String("stale_endpoint".to_owned())
    );

    // `start` must acquire released OS lock, safely overwrite stale endpoint, and report recovered_stale_instance
    let (rec_code, rec_body) = run(&["start"]);
    assert_eq!(rec_code, 0);
    assert_eq!(
        rec_body["status"]["recovered_stale_instance"].as_str(),
        Some(killed_instance_id.as_str())
    );
    assert_ne!(
        rec_body["status"]["instance_id"].as_str(),
        Some(killed_instance_id.as_str())
    );

    let (final_stop, _) = run(&["stop"]);
    assert_eq!(final_stop, 0);
    let (neighbor_code, neighbor_after) = neighbor(&["status"]);
    assert_eq!(neighbor_code, 0);
    assert_eq!(neighbor_after["status"]["instance_id"], neighbor_instance);
    assert_eq!(neighbor(&["stop"]).0, 0);
}

#[test]
fn cli_stop_requires_the_shutdown_receipt_even_after_lock_release() {
    let temp = TempDirGuard::new("shutdown-receipt");
    let dir = temp.0.join("data");
    assert_eq!(run_cli_json(&dir, &["start"]).0, 0);
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    fs::create_dir(paths.runtime_dir.join("shutdown.json")).unwrap();
    let (code, _) = run_cli_json(&dir, &["stop"]);
    assert_ne!(code, 0);
    assert!(mnemosyne_platform::DataDirLock::is_unlocked(
        &paths.lock_file
    ));
    assert!(!paths.endpoint_file.exists());
}

#[test]
fn environment_credentials_are_caller_managed_and_not_written_to_the_backend() {
    let temp = TempDirGuard::new("env-credential");
    let dir = temp.0.join("data");
    let first = mnemosyne_platform::SecretToken::generate().unwrap();
    let next = mnemosyne_platform::SecretToken::generate().unwrap();
    let cli = |token: &str, args: &[&str]| run_cli_args(&dir, None, Some(token), args);
    let (code, before) = cli(first.as_hex_str(), &["start"]);
    assert_eq!(code, 0);
    assert_eq!(before["status"]["credential_backend"], "env_override");
    assert_eq!(
        before["status"]["capabilities"]["credential_rotation"],
        false
    );
    assert_ne!(cli(first.as_hex_str(), &["token", "rotate"]).0, 0);
    assert_ne!(cli(first.as_hex_str(), &["token", "revoke"]).0, 0);
    assert_eq!(cli(first.as_hex_str(), &["status"]).0, 0);
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    assert!(!paths.secret_file.exists());
    assert_eq!(cli(first.as_hex_str(), &["stop"]).0, 0);
    assert_eq!(cli(next.as_hex_str(), &["start"]).0, 0);
    assert_ne!(cli(first.as_hex_str(), &["status"]).0, 0);
    assert_eq!(cli(next.as_hex_str(), &["stop"]).0, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_thin_bridge_protocol_integrity_token_rotation_daemon_restart_and_eof() {
    let temp = TempDirGuard::new("stdio-bridge");
    let data_dir = temp.0.join("d");

    // 1. Start Daemon #1
    let (c1, b1) = run_cli_json(&data_dir, &["start"]);
    assert_eq!(c1, 0);
    let inst_1 = b1["status"]["instance_id"]
        .as_str()
        .expect("inst_1")
        .to_owned();

    // 2. Spawn `mnemosyne mcp` thin bridge subprocess
    let mut bridge = TokioCommand::new(bin_path())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--credential-backend")
        .arg("file")
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn mnemosyne mcp");

    let mut bridge_stdin = bridge.stdin.take().expect("bridge stdin");
    let bridge_stdout = bridge.stdout.take().expect("bridge stdout");
    let mut lines = BufReader::new(bridge_stdout).lines();

    async fn send_rpc(
        stdin: &mut tokio::process::ChildStdin,
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        msg: Value,
        expect_reply: bool,
    ) -> Option<Value> {
        let mut raw = serde_json::to_string(&msg).expect("json");
        raw.push('\n');
        stdin.write_all(raw.as_bytes()).await.expect("write stdin");
        stdin.flush().await.expect("flush stdin");
        if !expect_reply {
            return None;
        }
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("stdout line timeout")
            .expect("stdout read io")
            .expect("unexpected EOF on bridge stdout");
        // Assert EVERY line on stdout is pure JSON-RPC 2.0 (zero log pollution on stdout!)
        let parsed: Value =
            serde_json::from_str(&line).expect("stdout emitted non-JSON protocol pollution");
        assert_eq!(parsed["jsonrpc"], Value::String("2.0".to_owned()));
        Some(parsed)
    }

    // Initialize + notifications/initialized + tools/list + tools/call(daemon_health)
    let init_res = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "phase1b-stdio-test", "version": "1.0" }
            }
        }),
        true,
    )
    .await
    .expect("init reply");
    assert_eq!(init_res["result"]["protocolVersion"], "2025-11-25");

    let _ = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        false,
    )
    .await;

    let list_res = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        true,
    )
    .await
    .expect("tools/list reply");
    let tool_names: Vec<&str> = list_res["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tool_names, vec!["daemon_health"]);

    let call_1 = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call_1");
    let health_1: Value = serde_json::from_str(
        call_1["result"]["content"][0]["text"]
            .as_str()
            .expect("health text"),
    )
    .expect("parse health_1");
    assert_eq!(health_1["instance_id"].as_str(), Some(inst_1.as_str()));
    assert_eq!(health_1["credential_generation"].as_u64(), Some(1));

    // 3. Rotate token while `mnemosyne mcp` stays open -> bridge catches 401 once, reloads token, succeeds!
    let (rot_code, _) = run_cli_json(&data_dir, &["token", "rotate"]);
    assert_eq!(rot_code, 0);

    let call_after_rot = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call after token rotate");
    let health_rot: Value = serde_json::from_str(
        call_after_rot["result"]["content"][0]["text"]
            .as_str()
            .expect("health_rot text"),
    )
    .expect("parse health_rot");
    assert_eq!(health_rot["instance_id"].as_str(), Some(inst_1.as_str()));
    assert_eq!(health_rot["credential_generation"].as_u64(), Some(2));

    // 4. Restart Daemon onto a brand-new port & instance_id while `mnemosyne mcp` stays open!
    assert_eq!(run_cli_json(&data_dir, &["stop"]).0, 0);
    let (c2, b2) = run_cli_json(&data_dir, &["start"]);
    assert_eq!(c2, 0);
    let inst_2 = b2["status"]["instance_id"]
        .as_str()
        .expect("inst_2")
        .to_owned();
    assert_ne!(inst_1, inst_2);

    let call_after_restart = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call after daemon restart");
    let health_2: Value = serde_json::from_str(
        call_after_restart["result"]["content"][0]["text"]
            .as_str()
            .expect("health_2 text"),
    )
    .expect("parse health_2");
    assert_eq!(
        health_2["instance_id"].as_str(),
        Some(inst_2.as_str()),
        "thin bridge must transparently discover restarted daemon and re-handshake"
    );

    // 5. Stop Daemon #2, write incompatible major version 2.0 endpoint, verify fast-fail UNSUPPORTED
    assert_eq!(run_cli_json(&data_dir, &["stop"]).0, 0);
    let paths = resolve_and_prepare_paths(Some(&data_dir), None).expect("paths");
    let future_ep = json!({
        "schema_version": ENDPOINT_SCHEMA_VERSION,
        "control_protocol_version": "2.0",
        "instance_id": Uuid::new_v4(),
        "data_dir_id": paths.data_dir_id,
        "pid": 1,
        "http_addr": "127.0.0.1:49999",
        "mcp_path": "/mcp",
        "control_path": "/control/v1",
        "started_at_unix_ms": 1,
        "credential_backend": "protected_secret_file",
        "credential_generation": 1
    });
    mnemosyne_platform::write_private_file_atomic(
        &paths.endpoint_file,
        serde_json::to_vec(&future_ep).expect("json").as_slice(),
    )
    .expect("write v2.0 endpoint");

    let ver_err = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/list", "params": {} }),
        true,
    )
    .await
    .expect("version mismatch reply");
    assert_eq!(ver_err["error"]["code"].as_i64(), Some(-32003));
    assert!(
        ver_err["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("UNSUPPORTED")
    );

    // 6. Close stdin -> `mnemosyne mcp` must exit cleanly with status 0!
    drop(bridge_stdin);
    let exit_status = tokio::time::timeout(Duration::from_secs(3), bridge.wait())
        .await
        .expect("bridge exit timeout")
        .expect("bridge wait");
    assert!(exit_status.success(), "bridge must exit 0 on stdin EOF");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_bridge_never_replays_in_flight_tools_call_and_supports_cancellation() {
    let temp = TempDirGuard::new("no-replay");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("d")), None).expect("paths");
    let creds = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (_, backend) = creds.initialize_or_rotate(true).expect("init token");

    // Mock upstream HTTP server that counts received `tools/call` requests and drops mid-flight
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = listener.local_addr().expect("mock addr");

    let ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
        instance_id: Uuid::new_v4(),
        data_dir_id: paths.data_dir_id.clone(),
        pid: std::process::id(),
        http_addr: mock_addr,
        mcp_path: DEFAULT_MCP_PATH.to_owned(),
        control_path: DEFAULT_CONTROL_PATH.to_owned(),
        started_at_unix_ms: 1,
        credential_backend: backend,
        credential_generation: 1,
        credential_revoked: false,
    };
    write_endpoint_atomic(&paths, &ep).expect("write endpoint");

    let tools_call_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&tools_call_hits);
    let stalled = Arc::new(tokio::sync::Notify::new());
    let disconnected = Arc::new(tokio::sync::Notify::new());
    let server_stalled = stalled.clone();
    let server_disconnected = disconnected.clone();

    let mock_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&hits_clone);
            let stalled = server_stalled.clone();
            let disconnected = server_disconnected.clone();
            tokio::spawn(async move {
                let mut request = Vec::with_capacity(8192);
                let req_str = loop {
                    if request.len() == request.capacity() {
                        return;
                    }
                    match sock.read_buf(&mut request).await {
                        Ok(n) if n > 0 => {}
                        _ => return,
                    }
                    let text = String::from_utf8_lossy(&request);
                    if let Some((headers, body)) = text.split_once("\r\n\r\n")
                        && let Some(length) = headers.lines().find_map(|line| {
                            let (header, value) = line.split_once(':')?;
                            header
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        && body.len() >= length
                    {
                        break text;
                    }
                };
                if req_str.contains("\"tools/call\"") {
                    let prev = counter.fetch_add(1, Ordering::AcqRel);
                    if prev == 0 {
                        // First tools/call: drop socket mid-execution AFTER receiving bytes!
                        drop(sock);
                    } else {
                        stalled.notify_one();
                        let mut drain = Vec::new();
                        let _ = sock.read_to_end(&mut drain).await;
                        disconnected.notify_one();
                    }
                } else if req_str.contains("\"ping\"") || req_str.contains("\"initialize\"") {
                    let body = if req_str.contains("\"ping\"") {
                        r#"{"jsonrpc":"2.0","id":99,"result":{}}"#
                    } else {
                        r#"{"jsonrpc":"2.0","id":49,"result":{"serverInfo":{"name":"mock","version":"1.0"}}}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let (mut client_write, bridge_read) = tokio::io::duplex(16 * 1024);
    let (bridge_write, client_read) = tokio::io::duplex(16 * 1024);

    let mut cfg = StdioBridgeConfig::new(paths, CredentialPolicy::ProtectedFileOnly);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.max_reconnect_attempts = 3;

    let bridge_task =
        tokio::spawn(async move { run_stdio_bridge_io(bridge_read, bridge_write, cfg).await });
    let mut out_lines = BufReader::new(client_read).lines();

    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":49,\"method\":\"initialize\"}\n")
        .await
        .unwrap();
    let malformed_init = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let init_error: Value = serde_json::from_str(&malformed_init).unwrap();
    assert_eq!(init_error["id"], 49);
    assert_eq!(init_error["error"]["code"], -32603);

    // 1. Send `tools/call` (id=50) -> mock server drops connection AFTER receiving request bytes.
    // Bridge MUST return error immediately and MUST NOT replay `tools/call` (hits == 1, NOT 4!).
    let call_msg = json!({
        "jsonrpc": "2.0",
        "id": 50,
        "method": "tools/call",
        "params": { "name": "mutating_tool", "arguments": {} }
    })
    .to_string()
        + "\n";
    client_write
        .write_all(call_msg.as_bytes())
        .await
        .expect("write id=50");

    let err_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
        .await
        .expect("timeout")
        .expect("io")
        .expect("line");
    let err_json: Value = serde_json::from_str(&err_line).expect("json");
    assert_eq!(err_json["id"], 50);
    assert!(
        err_json["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not auto-replayed")
    );
    assert_eq!(
        tools_call_hits.load(Ordering::Acquire),
        1,
        "mutating tools/call must NEVER be auto-replayed after transmission"
    );

    // 2. Send stalling `tools/call` (id=88), immediately cancel via `notifications/cancelled`,
    // then send `ping` (id=99) and close stdin -> must complete quickly without waiting 5s!
    let stall_msg = json!({
        "jsonrpc": "2.0",
        "id": 88,
        "method": "tools/call",
        "params": { "name": "slow_tool", "arguments": {} }
    })
    .to_string()
        + "\n";
    let cancel_msg = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 88 }
    })
    .to_string()
        + "\n";
    let ping_msg = json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }).to_string() + "\n";

    client_write
        .write_all(stall_msg.as_bytes())
        .await
        .expect("write stall");
    tokio::time::timeout(Duration::from_secs(1), stalled.notified())
        .await
        .expect("request sent");
    client_write
        .write_all(stall_msg.as_bytes())
        .await
        .expect("send duplicate ID");
    let duplicate = tokio::time::timeout(Duration::from_secs(1), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let duplicate: Value = serde_json::from_str(&duplicate).unwrap();
    assert_eq!(duplicate["id"], Value::Null);
    assert!(
        duplicate["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already in use")
    );
    assert_eq!(tools_call_hits.load(Ordering::Acquire), 2);
    client_write
        .write_all(cancel_msg.as_bytes())
        .await
        .expect("write cancel");
    tokio::time::timeout(Duration::from_secs(1), disconnected.notified())
        .await
        .expect("cancellation must close the upstream socket before its request deadline");
    client_write
        .write_all(ping_msg.as_bytes())
        .await
        .expect("write ping");

    let ping_line = tokio::time::timeout(Duration::from_secs(1), out_lines.next_line())
        .await
        .expect("cancelled request must not block subsequent frames")
        .expect("io")
        .expect("ping reply");
    let ping_json: Value = serde_json::from_str(&ping_line).expect("json");
    assert_eq!(ping_json["id"], 99);

    drop(client_write);
    tokio::time::timeout(Duration::from_secs(1), bridge_task)
        .await
        .expect("bridge exits promptly after cancel + EOF")
        .expect("join")
        .expect("bridge ok");
    mock_server.abort();
}

#[tokio::test]
async fn stdio_reports_oversize_before_newline_and_eof_can_interrupt_output_backpressure() {
    let temp = TempDirGuard::new("frame-budget");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let mut cfg = StdioBridgeConfig::new(paths, CredentialPolicy::ProtectedFileOnly);
    cfg.max_frame_bytes = 64;
    let (mut stdin, reader) = tokio::io::duplex(256);
    let (writer, mut stdout) = tokio::io::duplex(1);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));

    stdin.write_all(&[b'x'; 65]).await.unwrap();
    let mut first_byte = [0; 1];
    tokio::time::timeout(Duration::from_secs(1), stdout.read_exact(&mut first_byte))
        .await
        .expect("oversized frame must be detected without waiting for newline")
        .unwrap();
    assert_eq!(first_byte, [b'{']);
    // Do not drain the error response. EOF must still stop the bridge.
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn stdio_closes_when_the_output_queue_saturates() {
    let temp = TempDirGuard::new("stdout-cap");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let cfg = StdioBridgeConfig::new(paths, CredentialPolicy::ProtectedFileOnly);
    let (mut stdin, reader) = tokio::io::duplex(256);
    let (writer, _unread_stdout) = tokio::io::duplex(1);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));
    stdin.write_all(&b"{\n".repeat(24)).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("queue saturation must end the bridge before the write deadline")
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("stdout response queue is full"));
}

#[tokio::test]
async fn stdio_caps_in_flight_requests_and_closes_them_at_eof() {
    let temp = TempDirGuard::new("stdio-cap");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let manager = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (_, backend) = manager.initialize_or_rotate(true).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_endpoint_atomic(
        &paths,
        &EndpointMetadata {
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
        },
    )
    .unwrap();
    let cfg = StdioBridgeConfig::new(paths, CredentialPolicy::ProtectedFileOnly);
    let (mut stdin, reader) = tokio::io::duplex(8192);
    let (writer, stdout) = tokio::io::duplex(8192);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));
    for id in 0..24 {
        stdin
            .write_all(
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n").as_bytes(),
            )
            .await
            .unwrap();
    }
    let mut lines = BufReader::new(stdout).lines();
    let mut sockets = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        for _ in 0..8 {
            let line = lines.next_line().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["error"]["code"],
                -32004
            );
        }
        for _ in 0..16 {
            sockets.push(listener.accept().await.unwrap().0);
        }
    })
    .await
    .expect("16 requests admitted, 8 rate limited");
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for mut socket in sockets {
        let mut drained = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(1), socket.read_to_end(&mut drained))
            .await
            .expect("accepted sockets must close promptly");
        assert!(
            result.is_ok()
                || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset)
        );
    }
}
