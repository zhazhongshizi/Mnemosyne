use mnemosyne_bridge::{LoopbackRequest, send_loopback_http_once};

use super::*;

pub(super) fn identity(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Value {
    let mut command = vec!["identity"];
    command.extend(args);
    let mut child = cli_command(dir, None, None, &command)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(data) = stdin {
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), data).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn arguments(name: &str, values: Value) -> Value {
    json!({"name":name,"arguments":values})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protected_http_and_stdio_share_receipts_and_budget() {
    let temp = TempDirGuard::new("phase1e-protection");
    let dir = temp.0.join("data");
    let mut daemon = foreground_daemon(&dir, None);
    await_ready(&mut daemon, &dir, None);
    let project = identity(&dir, &["create-project", "isolated"], None);
    let project = project["project_id"].as_str().unwrap();
    let agent = identity(&dir, &["create-agent"], None);
    let agent = agent["principal_id"].as_str().unwrap();
    identity(&dir, &["grant", agent, project, "write"], None);
    let enabled = identity(
        &dir,
        &["enable-project-write-protection", project, "--confirm"],
        None,
    );
    assert_eq!(enabled["state"], "protected");
    let status = identity(
        &dir,
        &[
            "project-write-protection-status",
            project,
            "--principal-id",
            agent,
        ],
        None,
    );
    let cred = identity(
        &dir,
        &["issue-credential", agent, "--ttl-seconds", "600"],
        None,
    );
    let credential = cred["credential_id"].as_str().unwrap();
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let endpoint = mnemosyne_platform::read_endpoint_checked(&paths).unwrap();
    let token = CredentialManager::for_agent(
        &paths,
        CredentialPolicy::ProtectedFileOnly,
        CredentialId(Uuid::parse_str(credential).unwrap()),
    )
    .load_agent(CredentialId(Uuid::parse_str(credential).unwrap()))
    .unwrap();
    let http = |id, method: &'static str, params| {
        let packet = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let endpoint = &endpoint;
        let token = &token;
        async move {
            let response = send_loopback_http_once(LoopbackRequest {
                addr: endpoint.http_addr,
                method: "POST".parse().unwrap(),
                path: DEFAULT_MCP_PATH,
                token,
                mcp_protocol_version: Some("2025-11-25"),
                body: Some(packet.to_string().into()),
                connect_timeout: Duration::from_secs(2),
                request_timeout: Duration::from_secs(5),
            })
            .await
            .unwrap();
            (
                response.status,
                serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null),
            )
        }
    };
    let write = |key| {
        arguments(
            "memory_write",
            json!({"project_id":project,"idempotency_key":key,"kind":"working",
        "content":{"title":"synthetic","body":"蓝😀"}}),
        )
    };
    let discover = arguments("project_list", json!({}));
    let (code, without_permit) = http(10, "tools/call", discover.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_str::<Value>(
            without_permit["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        json!({"items":[{"project_id":project,"name":"isolated"}],"next_after_project_id":null})
    );
    let (status_code, denied) = http(1, "tools/call", write("same-key")).await;
    assert_eq!(status_code, 200);
    assert_eq!(denied["error"]["data"]["reason"], "write_permit_required");
    let (_, blocked) = http(
        2,
        "tools/call",
        arguments("project_context", json!({"project_id":Uuid::new_v4()})),
    )
    .await;
    assert!(blocked["error"].is_object());
    let rejected_admin=send_loopback_http_once(LoopbackRequest {
        addr:endpoint.http_addr,method:"POST".parse().unwrap(),path:&format!("{DEFAULT_CONTROL_PATH}/identity"),token:&token,
        mcp_protocol_version:None,body:Some(json!({"operation":"enable_project_write_protection","project_id":project,"confirm":true}).to_string().into()),
        connect_timeout:Duration::from_secs(2),request_timeout:Duration::from_secs(5),
    }).await.unwrap();
    assert_eq!(rejected_admin.status, 403);

    let issue_id = Uuid::new_v4();
    let payload = json!({"project_id":project,"principal_id":agent,"credential_id":credential,"issue_request_id":issue_id,
        "expected_auth_version":status["grant"]["auth_version"],"expected_write_generation":status["write_generation"],
        "ttl_ms":720000,"run_deadline_ms":status["last_accepted_ms"].as_i64().unwrap()+720000,
        "max_writes":2,"max_bytes_per_write":8192,"max_total_bytes":12288,
        "operations":[{"operation":"memory_write","max_writes":1},{"operation":"session_checkpoint","max_writes":1}]});
    let issued = identity(
        &dir,
        &["issue-project-write-permit"],
        Some(payload.to_string().as_bytes()),
    );
    assert_eq!(issued["state"], "active");
    let (_, accepted) = http(3, "tools/call", write("same-key")).await;
    assert!(accepted["result"].is_object(), "{accepted}");

    let mut bridge = TokioCommand::from(cli_command(
        &dir,
        None,
        None,
        &["mcp", "--agent-credential", credential],
    ))
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let mut output = BufReader::new(bridge.stdout.take().unwrap()).lines();
    async fn rpc(
        input: &mut tokio::process::ChildStdin,
        output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        id: u32,
        method: &str,
        payload: Value,
    ) -> Value {
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":payload});
        input
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(6), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["id"], id);
        parsed
    }
    let init = rpc(
        &mut input,
        &mut output,
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25",
        "capabilities":{},"clientInfo":{"name":"phase-1e-synthetic","version":"1"}}),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let permit = || {
        identity(
            &dir,
            &[
                "project-write-protection-status",
                project,
                "--permit-id",
                issued["permit_id"].as_str().unwrap(),
            ],
            None,
        )["permit"]
            .clone()
    };
    let before = permit();
    assert_eq!(before["used_writes"], 1);
    let (code, via_http) = http(11, "tools/call", discover.clone()).await;
    assert_eq!(code, 200);
    let via_stdio = rpc(&mut input, &mut output, 12, "tools/call", discover).await;
    assert_eq!(via_http["result"], without_permit["result"]);
    assert_eq!(via_stdio["result"], without_permit["result"]);
    assert_eq!(permit(), before);
    let duplicate = rpc(&mut input, &mut output, 2, "tools/call", write("same-key")).await;
    assert_eq!(duplicate["result"], accepted["result"]);
    let http = http(4, "tools/call", write("blocked")).await;
    let stdio = rpc(&mut input, &mut output, 3, "tools/call", write("blocked")).await;
    assert_eq!(http.0, 200);
    assert_eq!(http.1["error"], stdio["error"]);
    assert_eq!(stdio["error"]["data"]["reason"], "write_budget_exceeded");
    let saved=rpc(&mut input,&mut output,4,"tools/call",arguments("session_checkpoint",json!({
        "project_id":project,"idempotency_key":"checkpoint","title":"synthetic","completed":["done"]
    }))).await;
    assert!(saved["result"].is_object());
    let detail = identity(
        &dir,
        &["protected-write-outcome", project, agent, "memory_write"],
        Some(b"same-key\n"),
    );
    assert_eq!(detail["state"], "committed");
    assert_eq!(detail["permit_id"], issued["permit_id"]);
    drop(input);
    assert!(
        tokio::time::timeout(Duration::from_secs(6), bridge.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
}

// Historical CI `--exact` entry point: verifies the fixed v12 baseline binary rejects
// the latest schema produced by the current Daemon (both clean shutdown and WAL).
#[test]
#[ignore = "requires the real v12 binary built from the fixed baseline"]
fn real_v12_binary_rejects_v13_database_and_v13_wal() {
    let baseline = PathBuf::from(env::var_os("MNEMOSYNE_TEST_V12_BIN").expect("fixed v12 binary"));
    for leave_wal in [false, true] {
        let temp = TempDirGuard::new("phase1e-old-schema");
        let dir = temp.0.join("data");
        let runtime = temp.0.join("runtime");
        let old_daemon = || {
            let mut command = Command::new(&baseline);
            command
                .arg("--data-dir")
                .arg(&dir)
                .arg("--runtime-dir")
                .arg(&runtime)
                .args(["--credential-backend", "file", "daemon"])
                .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
            command
        };
        let mut old = StdChildGuard(Some(
            old_daemon()
                .arg("--json")
                .stderr(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        await_ready(&mut old, &dir, Some(&runtime));
        let missing = cli_command(
            &dir,
            Some(&runtime),
            None,
            &[
                "identity",
                "project-write-protection-status",
                &Uuid::new_v4().to_string(),
            ],
        )
        .output()
        .unwrap();
        assert!(!missing.status.success());
        assert!(String::from_utf8_lossy(&missing.stderr).contains("UNSUPPORTED"));
        assert_eq!(run_cli_args(&dir, Some(&runtime), None, &["stop"]).0, 0);
        assert!(await_daemon_exit(&mut old).unwrap().success());
        let mut daemon = foreground_daemon(&dir, Some(&runtime));
        await_ready(&mut daemon, &dir, Some(&runtime));
        let (code, project) = run_cli_args(
            &dir,
            Some(&runtime),
            None,
            &["identity", "create-project", "legacy-reject"],
        );
        assert_eq!(code, 0);
        let project = project["project_id"].as_str().unwrap();
        assert_eq!(
            run_cli_args(
                &dir,
                Some(&runtime),
                None,
                &[
                    "identity",
                    "enable-project-write-protection",
                    project,
                    "--confirm"
                ]
            )
            .0,
            0
        );
        let paths = resolve_and_prepare_paths(Some(&dir), Some(&runtime)).unwrap();
        if leave_wal {
            let child = daemon.0.as_mut().unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            let mut wal = paths.db_file.clone().into_os_string();
            wal.push("-wal");
            assert!(fs::metadata(PathBuf::from(wal)).unwrap().len() > 32);
        } else {
            assert_eq!(run_cli_args(&dir, Some(&runtime), None, &["stop"]).0, 0);
            assert!(await_daemon_exit(&mut daemon).unwrap().success());
        }
        let mut denied = StdChildGuard(Some(
            old_daemon()
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let rejected = await_daemon_exit(&mut denied).expect("v12 must fail closed promptly");
        assert!(!rejected.success());
        let mut stderr = String::new();
        std::io::Read::read_to_string(
            &mut denied.0.as_mut().unwrap().stderr.take().unwrap(),
            &mut stderr,
        )
        .unwrap();
        let expected_err = format!(
            "database schema version {} exceeds maximum supported version 12",
            mnemosyne_protocol::overview::OVERVIEW_SCHEMA_VERSION
        );
        assert!(stderr.contains(&expected_err), "{stderr}");
        assert_ne!(run_cli_args(&dir, Some(&runtime), None, &["status"]).0, 0);

        let mut latest = foreground_daemon(&dir, Some(&runtime));
        await_ready(&mut latest, &dir, Some(&runtime));
        let (code, protection) = run_cli_args(
            &dir,
            Some(&runtime),
            None,
            &["identity", "project-write-protection-status", project],
        );
        assert_eq!(code, 0);
        assert_eq!(protection["state"], "protected");
        assert_eq!(run_cli_args(&dir, Some(&runtime), None, &["stop"]).0, 0);
        assert!(await_daemon_exit(&mut latest).unwrap().success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enable_timeout_reconciles_by_project_without_sending_enable_again() {
    use mnemosyne_bridge::{BridgeError, ControlClient};
    use mnemosyne_protocol::identity::{AdminIdentityRequest, ProjectId};
    let temp = TempDirGuard::new("write-guard-enable-timeout");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("isolated")), None).unwrap();
    let (_, backend) = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .initialize_or_rotate(true)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let id = Uuid::new_v4();
    let project_id = ProjectId(Uuid::new_v4());
    let ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.into(),
        instance_id: id,
        data_dir_id: paths.data_dir_id.clone(),
        pid: std::process::id(),
        http_addr: addr,
        mcp_path: DEFAULT_MCP_PATH.into(),
        control_path: DEFAULT_CONTROL_PATH.into(),
        started_at_unix_ms: 1,
        credential_backend: backend,
        credential_generation: 1,
        credential_revoked: false,
    };
    write_endpoint_atomic(&paths, &ep).unwrap();
    let status = json!({"instance_id":id,"control_protocol_version":CONTROL_PROTOCOL_VERSION,
        "http_addr":addr,"credential_backend":backend,"credential_generation":1,"rejected_connections":0,
        "storage":{"sqlite_version":"fixture","journal_mode":"wal","foreign_keys_enabled":true,
            "integrity_ok":true,"schema_version":14},
        "capabilities":{"singleton_daemon":true,"streamable_http_mcp":true,"stdio_bridge":true,
            "credential_rotation":true,"project_memory_crud":true,"project_write_permits_v1":true}
    });
    let mock = tokio::spawn(async move {
        for step in 0..4 {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let route = line.clone();
            let mut length = 0;
            loop {
                line.clear();
                stream.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
                assert!(!line.is_empty());
            }
            assert!(length < 8192);
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let (label, reply) = match step {
                0 | 2 => {
                    assert!(route.starts_with(&format!("GET {DEFAULT_CONTROL_PATH}/status ")));
                    ("200 OK", status.clone())
                }
                1 => {
                    assert!(route.starts_with(&format!("POST {DEFAULT_CONTROL_PATH}/identity ")));
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(request["operation"], "enable_project_write_protection");
                    assert_eq!(request["project_id"], json!(project_id));
                    (
                        "408 Request Timeout",
                        json!({"code":"UNAVAILABLE","message":"request handler timed out; result unknown"}),
                    )
                }
                _ => {
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(request["operation"], "project_write_protection_status");
                    assert_eq!(request["project_id"], json!(project_id));
                    (
                        "200 OK",
                        json!({"project_id":project_id,"state":"protected","enabled_at_ms":1}),
                    )
                }
            };
            let payload = reply.to_string();
            stream.get_mut().write_all(format!("HTTP/1.1 {label}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",payload.len()).as_bytes()).await.unwrap();
        }
    });
    let client = ControlClient::new(paths, CredentialPolicy::ProtectedFileOnly);
    let result = client
        .identity(&AdminIdentityRequest::EnableProjectWriteProtection {
            project_id,
            confirm: true,
        })
        .await;
    assert!(
        matches!(result, Err(BridgeError::OutcomeUnknown(hint)) if hint.contains(&project_id.0.to_string()))
    );
    let reconciled = client
        .identity(&AdminIdentityRequest::ProjectWriteProtectionStatus {
            project_id,
            principal_id: None,
            permit_id: None,
            issue_request_id: None,
        })
        .await
        .unwrap();
    assert_eq!(reconciled["state"], "protected");
    tokio::time::timeout(Duration::from_secs(5), mock)
        .await
        .unwrap()
        .unwrap();
}
