use std::{env, fs, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_bridge::{
    ControlClient, LoopbackRequest, UpstreamCallError, send_loopback_http_once,
};
use mnemosyne_daemon::{DaemonConfig, DaemonError, RunningDaemon};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, SecretToken, ensure_private_dir,
    loosen_permissions_for_testing, resolve_and_prepare_paths, write_endpoint_atomic,
};
use mnemosyne_protocol::identity::{
    AdminIdentityRequest as Admin, CredentialId, PrincipalId, ProjectId, Scope,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
    ENDPOINT_SCHEMA_VERSION, EndpointMetadata, ErrorCode,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use uuid::Uuid;

async fn call_identity_mcp(
    daemon: &RunningDaemon,
    token: &SecretToken,
    tool: &str,
    args: Value,
) -> (u16, Value) {
    let body = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":tool,"arguments":args}});
    let response = identity_http(daemon, token, DEFAULT_MCP_PATH, body).await;
    (
        response.status,
        serde_json::from_slice(&response.body).unwrap(),
    )
}

async fn identity_http(
    daemon: &RunningDaemon,
    token: &SecretToken,
    path: &str,
    body: Value,
) -> mnemosyne_bridge::LoopbackHttpResponse {
    send_loopback_http_once(LoopbackRequest {
        addr: daemon.endpoint().http_addr,
        method: Method::POST,
        path,
        token,
        mcp_protocol_version: Some("2025-11-25"),
        body: Some(Bytes::from(body.to_string())),
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .unwrap()
}

async fn identity_agent(
    control: &ControlClient,
    daemon: &RunningDaemon,
    ttl: u32,
) -> (PrincipalId, Value, CredentialId, SecretToken) {
    let agent = control.identity(&Admin::CreateAgent).await.unwrap();
    let principal = serde_json::from_value(agent["principal_id"].clone()).unwrap();
    let issued = control
        .identity(&Admin::IssueCredential {
            principal_id: principal,
            ttl_seconds: ttl,
        })
        .await
        .unwrap();
    let credential = serde_json::from_value(issued["credential_id"].clone()).unwrap();
    let manager = CredentialManager::for_agent(
        daemon.paths(),
        CredentialPolicy::ProtectedFileOnly,
        credential,
    );
    let token = manager.load_agent(credential).unwrap();
    assert!(!issued.to_string().contains(token.as_hex_str()));
    (principal, agent, credential, token)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_scope_uses_authenticated_subject_and_revocation_survives_restart() {
    let temp = TempDirGuard::new("identity");
    let config = DaemonConfig {
        data_dir: Some(temp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon = RunningDaemon::start(config.clone()).await.unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let a = control
        .identity(&Admin::CreateProject {
            name: "same name".to_owned(),
        })
        .await
        .unwrap();
    let b = control
        .identity(&Admin::CreateProject {
            name: "same name".to_owned(),
        })
        .await
        .unwrap();
    let a_id: ProjectId = serde_json::from_value(a["project_id"].clone()).unwrap();
    let b_id: ProjectId = serde_json::from_value(b["project_id"].clone()).unwrap();
    assert_ne!(a_id, b_id);
    let (alice, alice_info, a_credential, a_token) = identity_agent(&control, &daemon, 600).await;
    let (bob, bob_info, _, b_token) = identity_agent(&control, &daemon, 600).await;
    let (_, _, _, expiring_token) = identity_agent(&control, &daemon, 1).await;
    assert_ne!(alice, bob);
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &b_token,
            "project_context",
            json!({"project_id":b_id})
        )
        .await
        .0,
        403
    );
    let a_grant = control
        .identity(&Admin::SetGrant {
            principal_id: alice,
            project_id: a_id,
            scope: Some(Scope::Read),
        })
        .await
        .unwrap();
    let b_grant = control
        .identity(&Admin::SetGrant {
            principal_id: bob,
            project_id: b_id,
            scope: Some(Scope::Write),
        })
        .await
        .unwrap();
    let (status, body) = call_identity_mcp(
        &daemon,
        &a_token,
        "project_context",
        json!({"project_id":a_id}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let result: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["agent_id"], alice_info["agent_id"]);
    assert_eq!(result["session_id"], a_grant["session_id"]);
    assert_eq!(result["principal_id"], json!(alice));
    let (status, body) = call_identity_mcp(
        &daemon,
        &b_token,
        "project_check_write",
        json!({"project_id":b_id}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let result: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["agent_id"], bob_info["agent_id"]);
    assert_eq!(result["session_id"], b_grant["session_id"]);
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &a_token,
            "project_check_write",
            json!({"project_id":a_id})
        )
        .await
        .0,
        403
    );
    let denied = call_identity_mcp(
        &daemon,
        &a_token,
        "project_context",
        json!({"project_id":b_id}),
    )
    .await;
    assert_eq!(denied.0, 403);
    assert_eq!(
        denied,
        call_identity_mcp(
            &daemon,
            &a_token,
            "project_context",
            json!({"project_id":Uuid::new_v4()})
        )
        .await
    );
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &b_token,
            "project_context",
            json!({"project_id":a_id})
        )
        .await
        .0,
        403
    );
    for (key, value) in [
        ("principal_id", json!(bob)),
        ("agent_id", bob_info["agent_id"].clone()),
        ("session_id", b_grant["session_id"].clone()),
        ("cwd", json!("/forged")),
        ("workspace_path", json!("/forged")),
    ] {
        let mut args = json!({"project_id":b_id});
        args[key] = value;
        let (_, body) = call_identity_mcp(&daemon, &a_token, "project_context", args).await;
        assert!(
            body["error"].is_object() || body["result"]["isError"] == true,
            "{body}"
        );
    }
    for (suffix, body) in [
        (
            "/identity",
            json!(Admin::SetGrant {
                principal_id: alice,
                project_id: b_id,
                scope: Some(Scope::Write)
            }),
        ),
        (
            "/identity",
            json!(Admin::CreateProject {
                name: "forged".to_owned()
            }),
        ),
        (
            "/identity",
            json!(Admin::RevokeCredential {
                credential_id: a_credential
            }),
        ),
        ("/shutdown", json!({})),
        ("/token/rotate", json!({})),
        ("/token/revoke", json!({})),
        ("/purge", json!({})),
    ] {
        assert_eq!(
            identity_http(
                &daemon,
                &a_token,
                &format!("{DEFAULT_CONTROL_PATH}{suffix}"),
                body
            )
            .await
            .status,
            403
        );
    }
    let raw_admin = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly)
        .load(None)
        .unwrap()
        .0;
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &raw_admin,
            "project_context",
            json!({"project_id":a_id})
        )
        .await
        .0,
        403
    );
    let same_bytes_wrong_family = SecretToken::parse_hex(a_token.as_hex_str()).unwrap();
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &same_bytes_wrong_family,
            "project_context",
            json!({"project_id":a_id})
        )
        .await
        .0,
        401
    );
    let endpoint_text = fs::read_to_string(&daemon.paths().endpoint_file).unwrap();
    assert!(!endpoint_text.contains(a_token.as_hex_str()));
    assert!(!endpoint_text.contains(&a_credential.0.to_string()));

    let (mut in_flight, frame) =
        accepted_identity_headers(&daemon, &b_token, "project_check_write", b_id).await;
    let downgraded = control
        .identity(&Admin::SetGrant {
            principal_id: bob,
            project_id: b_id,
            scope: Some(Scope::Read),
        })
        .await
        .unwrap();
    assert_eq!(downgraded["session_id"], b_grant["session_id"]);
    let denied = complete_identity_request(&mut in_flight, &frame).await;
    assert!(denied.starts_with("HTTP/1.1 403"));

    let (mut in_flight, frame) =
        accepted_identity_headers(&daemon, &a_token, "project_context", a_id).await;
    control
        .identity(&Admin::RevokeCredential {
            credential_id: a_credential,
        })
        .await
        .unwrap();
    let denied = complete_identity_request(&mut in_flight, &frame).await;
    assert!(denied.starts_with("HTTP/1.1 401"));
    assert!(!denied.contains("x-mnemosyne-instance:"));
    assert!(!daemon.cancellation_token().is_cancelled());
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &a_token,
            "project_context",
            json!({"project_id":a_id})
        )
        .await
        .0,
        401
    );
    let before = daemon.endpoint().instance_id;
    daemon.shutdown().await.unwrap();

    let restarted = RunningDaemon::start(config).await.unwrap();
    assert_ne!(before, restarted.endpoint().instance_id);
    assert_eq!(
        call_identity_mcp(
            &restarted,
            &a_token,
            "project_context",
            json!({"project_id":a_id})
        )
        .await
        .0,
        401
    );
    let (status, body) = call_identity_mcp(
        &restarted,
        &b_token,
        "project_context",
        json!({"project_id":b_id}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let result: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["session_id"], b_grant["session_id"]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        call_identity_mcp(&restarted, &expiring_token, "daemon_health", json!({}))
            .await
            .0,
        401
    );
    restarted.shutdown().await.unwrap();
}

async fn accepted_identity_headers(
    daemon: &RunningDaemon,
    token: &SecretToken,
    tool: &str,
    project_id: ProjectId,
) -> (TcpStream, String) {
    accepted_mcp_headers(daemon, token, tool, json!({"project_id": project_id})).await
}

async fn accepted_mcp_headers(
    daemon: &RunningDaemon,
    token: &SecretToken,
    tool: &str,
    args: Value,
) -> (TcpStream, String) {
    let addr = daemon.endpoint().http_addr;
    let mut conn = TcpStream::connect(addr).await.unwrap();
    let body = json!({"jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":{"name":tool,"arguments":args}})
    .to_string();
    let header = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\nExpect: 100-continue\r\nContent-Length: {}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nMCP-Protocol-Version: 2025-11-25\r\nConnection: close\r\n\r\n",
        token.to_bearer_header_value(),
        body.len()
    );
    conn.write_all(header.as_bytes()).await.unwrap();
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    tokio::time::timeout(Duration::from_secs(2), conn.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    (conn, body)
}

async fn complete_identity_request(conn: &mut TcpStream, body: &str) -> String {
    conn.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(3), conn.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

fn tool_value(body: &Value) -> Value {
    serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_http_rechecks_accepted_writes_and_bounds_results() {
    let temp = TempDirGuard::new("memory-http");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let admin = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let a = admin
        .identity(&Admin::CreateProject {
            name: "A".to_owned(),
        })
        .await
        .unwrap();
    let b = admin
        .identity(&Admin::CreateProject {
            name: "B".to_owned(),
        })
        .await
        .unwrap();
    let a: ProjectId = serde_json::from_value(a["project_id"].clone()).unwrap();
    let b: ProjectId = serde_json::from_value(b["project_id"].clone()).unwrap();
    let (alice, alice_info, selector, alice_token) = identity_agent(&admin, &daemon, 600).await;
    let (bob, _, _, bob_token) = identity_agent(&admin, &daemon, 600).await;
    let (_, _, _, no_grant) = identity_agent(&admin, &daemon, 600).await;
    let set_alice_grant = |scope| Admin::SetGrant {
        principal_id: alice,
        project_id: a,
        scope,
    };
    admin
        .identity(&set_alice_grant(Some(Scope::Write)))
        .await
        .unwrap();
    for (project_id, scope) in [(a, Scope::Read), (b, Scope::Write)] {
        admin
            .identity(&Admin::SetGrant {
                principal_id: bob,
                project_id,
                scope: Some(scope),
            })
            .await
            .unwrap();
    }
    let recon = Admin::ListAgentCredentials {
        principal_id: alice,
        after_credential_id: None,
    };
    let listed = admin.identity(&recon).await.unwrap();
    assert_eq!(listed["items"][0]["credential_id"], json!(selector));
    assert_eq!(listed["items"][0]["status"], "active");
    assert_eq!(listed["items"][0].as_object().unwrap().len(), 7);
    assert!(!listed.to_string().contains(alice_token.as_hex_str()));
    assert_eq!(
        identity_http(&daemon, &alice_token, "/control/v1/identity", json!(recon))
            .await
            .status,
        403
    );
    assert_eq!(
        identity_http(
            &daemon,
            &alice_token,
            "/control/v1/identity",
            json!(Admin::ClockRecoveryPreview)
        )
        .await
        .status,
        403
    );
    let clock_status = admin
        .identity(&Admin::ClockRecoveryStatus { recovery_id: None })
        .await
        .unwrap();
    assert_eq!(clock_status["write_generation"], 0);
    assert!(clock_status["recovery"].is_null());
    assert!(admin.identity(&Admin::ClockRecoveryPreview).await.is_err());

    let write = |project, key, body: String| {
        json!({"project_id":project, "kind":"decision",
        "idempotency_key":key,"content":{"title":"合成 #[%_]", "body":body,"tags":["%","_"],"evidence_ref":"opaque:fake"}})
    };
    let max_body = "\\\"".repeat(2048);
    let request = write(a, "write1", max_body.clone());
    let (mut lost, frame) =
        accepted_mcp_headers(&daemon, &alice_token, "memory_write", request.clone()).await;
    lost.write_all(frame.as_bytes()).await.unwrap();
    // The handler emits the success status only after COMMIT. Drop the
    // socket without reading the receipt, then recover it through the API.
    let mut success = [0; b"HTTP/1.1 200".len()];
    tokio::time::timeout(Duration::from_secs(2), lost.read_exact(&mut success))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&success, b"HTTP/1.1 200");
    drop(lost);
    let (status, body) =
        call_identity_mcp(&daemon, &alice_token, "memory_write", request.clone()).await;
    assert_eq!(status, 200, "{body}");
    let created = tool_value(&body);
    assert_eq!(created["revision"], 1);
    let id = &created["memory_id"];
    let get = |project| json!({"project_id":project,"memory_id":id});
    let (_, body) = call_identity_mcp(&daemon, &bob_token, "memory_get", get(a)).await;
    assert!(body.to_string().len() < 32 * 1024);
    let record = tool_value(&body);
    assert_eq!(record["content"]["body"], max_body);
    assert_eq!(record["source"]["agent_id"], alice_info["agent_id"]);
    assert_eq!(record["source"]["verification_status"], "unverified");
    for query in ["合成", "[%_]"] {
        let (status, result) = call_identity_mcp(
            &daemon,
            &bob_token,
            "memory_search",
            json!({"project_id":a,"query":query,"limit":1}),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(tool_value(&result)["items"][0]["memory_id"], *id);
    }
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &no_grant,
            "memory_search",
            json!({"project_id":a,"query":"合成"})
        )
        .await
        .0,
        403
    );

    assert_eq!(
        call_identity_mcp(&daemon, &bob_token, "memory_write", request.clone())
            .await
            .0,
        403
    );
    assert_eq!(
        call_identity_mcp(&daemon, &no_grant, "memory_get", get(a))
            .await
            .0,
        403
    );
    assert_eq!(
        call_identity_mcp(&daemon, &alice_token, "memory_get", get(b))
            .await
            .0,
        403
    );
    assert_eq!(
        call_identity_mcp(
            &daemon,
            &alice_token,
            "memory_write",
            write(b, "cross", "blocked".to_owned())
        )
        .await
        .0,
        403
    );
    let (_, body) = call_identity_mcp(&daemon, &bob_token, "memory_get", get(b)).await;
    assert_eq!(body["error"]["code"], -32004);
    let admin_token = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly)
        .load(None)
        .unwrap()
        .0;
    assert_eq!(
        call_identity_mcp(&daemon, &admin_token, "memory_get", get(a))
            .await
            .0,
        403
    );
    for field in [
        "principal_id",
        "agent_id",
        "session_id",
        "source_kind",
        "verification_status",
        "memory_id",
        "revision",
    ] {
        let mut forged = write(a, "invalid", "forged".to_owned());
        forged[field] = json!("forged");
        let (_, error) = call_identity_mcp(&daemon, &alice_token, "memory_write", forged).await;
        assert!(
            error["error"].is_object() || error["result"]["isError"] == true,
            "{error}"
        );
    }
    for (tool, args) in [
        ("memory_write", write(a, "oversize", "x".repeat(4097))),
        ("memory_list", json!({"project_id":a,"limit":17})),
        (
            "memory_write",
            write(a, "control-character", "text\0invalid".to_owned()),
        ),
    ] {
        let (_, error) = call_identity_mcp(&daemon, &alice_token, tool, args).await;
        assert_eq!(error["error"]["code"], -32602, "{error}");
    }
    for (status, scope) in [(403, Some(Scope::Read)), (403, None)] {
        let (mut conn, frame) =
            accepted_mcp_headers(&daemon, &alice_token, "memory_write", request.clone()).await;
        admin.identity(&set_alice_grant(scope)).await.unwrap();
        let denied = complete_identity_request(&mut conn, &frame).await;
        assert!(denied.starts_with(&format!("HTTP/1.1 {status}")));
        admin
            .identity(&set_alice_grant(Some(Scope::Write)))
            .await
            .unwrap();
    }
    let (mut conn, frame) = accepted_mcp_headers(
        &daemon,
        &alice_token,
        "memory_write",
        write(a, "revoked", "no commit".to_owned()),
    )
    .await;
    admin
        .identity(&Admin::RevokeCredential {
            credential_id: selector,
        })
        .await
        .unwrap();
    let denied = complete_identity_request(&mut conn, &frame).await;
    assert!(denied.starts_with("HTTP/1.1 401"));
    assert!(!denied.contains("x-mnemosyne-instance:"));
    let listed = admin.identity(&recon).await.unwrap();
    assert_eq!(listed["items"][0]["status"], "revoked");
    let (_, result) =
        call_identity_mcp(&daemon, &bob_token, "memory_list", json!({"project_id":a})).await;
    assert_eq!(tool_value(&result)["items"].as_array().unwrap().len(), 1);
    assert!(!daemon.cancellation_token().is_cancelled());
    daemon.shutdown().await.unwrap();
}

struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let p = env::temp_dir().join(format!("mnemosyne-daemon-{label}-{}", Uuid::new_v4()));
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
            std::thread::sleep(Duration::from_millis(10 * (i + 1)));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_runtime_base_keeps_discovery_credentials_and_cleanup_separate() {
    let temp = TempDirGuard::new("shared-runtime");
    let runtime = temp.0.join("runtime");
    ensure_private_dir(&runtime).expect("shared runtime base");
    let config = |name| DaemonConfig {
        data_dir: Some(temp.0.join(name)),
        runtime_dir: Some(runtime.clone()),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let (a, b) = tokio::join!(
        RunningDaemon::start(config("a")),
        RunningDaemon::start(config("b"))
    );
    let a = a.expect("start a");
    let b = b.expect("start b");
    let control_a = ControlClient::new(a.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let control_b = ControlClient::new(b.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    assert_ne!(a.paths().endpoint_file, b.paths().endpoint_file);
    assert_ne!(a.paths().secret_file, b.paths().secret_file);
    assert_eq!(
        control_a.status().await.unwrap().1.instance_id,
        a.endpoint().instance_id
    );
    assert_eq!(
        control_b.status().await.unwrap().1.instance_id,
        b.endpoint().instance_id
    );

    let duplicate = DaemonConfig {
        data_dir: Some(temp.0.join("a").join(".")),
        ..config("a")
    };
    assert!(matches!(
        RunningDaemon::start(duplicate).await,
        Err(DaemonError::Platform(PlatformError::AlreadyLocked(_)))
    ));
    a.shutdown().await.unwrap();
    assert_eq!(
        control_b.status().await.unwrap().1.instance_id,
        b.endpoint().instance_id
    );
    b.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_endpoint_takeover_singleton_enforcement_and_multi_datadir_isolation() {
    let temp = TempDirGuard::new("lifecycle");
    let dir_a = temp.0.join("dir_a");
    let paths_a = resolve_and_prepare_paths(Some(&dir_a), None).expect("paths");

    // Seed a stale endpoint.json from a simulated crashed process (dead port, no OS lock held)
    let stale_id = Uuid::new_v4();
    let stale_ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
        instance_id: stale_id,
        data_dir_id: paths_a.data_dir_id.clone(),
        pid: 999_999,
        http_addr: "127.0.0.1:9".parse().expect("addr"),
        mcp_path: DEFAULT_MCP_PATH.to_owned(),
        control_path: DEFAULT_CONTROL_PATH.to_owned(),
        started_at_unix_ms: 1,
        credential_backend: CredentialBackendKind::ProtectedSecretFile,
        credential_generation: 1,
        credential_revoked: false,
    };
    write_endpoint_atomic(&paths_a, &stale_ep).expect("seed stale endpoint");

    // Start Daemon A -> must acquire OS lock, detect stale_id, overwrite endpoint.json, and serve
    let cfg_a = DaemonConfig {
        data_dir: Some(dir_a.clone()),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon_a = RunningDaemon::start(cfg_a.clone())
        .await
        .expect("start daemon_a");
    assert_eq!(
        daemon_a.endpoint().http_addr.ip(),
        std::net::Ipv4Addr::LOCALHOST
    );

    let client_a = ControlClient::new(
        daemon_a.paths().clone(),
        CredentialPolicy::ProtectedFileOnly,
    );
    let (_, status_a) = client_a.status().await.expect("status_a");
    assert_eq!(status_a.instance_id, daemon_a.endpoint().instance_id);
    assert_eq!(status_a.recovered_stale_instance, Some(stale_id));
    assert!(status_a.storage.integrity_ok);
    assert_eq!(status_a.storage.journal_mode, "wal");
    assert!(status_a.storage.foreign_keys_enabled);
    assert!(!status_a.capabilities.project_memory_crud);
    assert!(status_a.capabilities.memory_transactions);

    // Second Daemon on SAME data_dir must fail immediately with AlreadyLocked without harming Daemon A
    let dup = RunningDaemon::start(cfg_a).await;
    assert!(matches!(
        dup,
        Err(DaemonError::Platform(PlatformError::AlreadyLocked(_)))
    ));
    let (_, status_after_dup) = client_a
        .status()
        .await
        .expect("daemon_a still healthy after duplicate start attempt");
    assert_eq!(
        status_after_dup.instance_id,
        daemon_a.endpoint().instance_id
    );

    // Separate data_dir B runs concurrently with distinct instance_id and SQLite DB
    let dir_b = temp.0.join("dir_b");
    let daemon_b = RunningDaemon::start(DaemonConfig {
        data_dir: Some(dir_b),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .expect("start daemon_b");
    assert_ne!(
        daemon_a.endpoint().instance_id,
        daemon_b.endpoint().instance_id
    );

    daemon_b.shutdown().await.expect("shutdown b");
    let ep_file_a = daemon_a.paths().endpoint_file.clone();
    daemon_a.shutdown().await.expect("shutdown a");
    assert!(
        !ep_file_a.exists(),
        "graceful shutdown must remove endpoint.json"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_refuses_startup_when_runtime_dir_has_insecure_permissions_or_acl() {
    let temp = TempDirGuard::new("bad-rt-acl");
    let data_dir = temp.0.join("data");
    let runtime_dir = temp.0.join("insecure_rt");
    ensure_private_dir(&data_dir).expect("data_dir");
    ensure_private_dir(&runtime_dir).expect("runtime_dir");
    loosen_permissions_for_testing(&runtime_dir, true).expect("loosen runtime_dir");

    let res = RunningDaemon::start(DaemonConfig {
        data_dir: Some(data_dir),
        runtime_dir: Some(runtime_dir),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await;
    assert!(matches!(
        res,
        Err(DaemonError::Platform(
            PlatformError::PermissionTooBroad { .. }
        ))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_guards_token_rotation_and_revocation_enforced() {
    let temp = TempDirGuard::new("http-sec");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        max_request_body_bytes: 4096,
        ..DaemonConfig::default()
    })
    .await
    .expect("start daemon");

    let addr = daemon.endpoint().http_addr;
    let creds = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly);
    let (tok_v1, _) = creds.load(None).expect("load v1 token");
    let mut wrong_instance = TcpStream::connect(addr).await.unwrap();
    wrong_instance.write_all(format!(
        "POST /control/v1/token/revoke HTTP/1.1\r\nHost: {addr}\r\n{}: {}\r\nAuthorization: {}\r\nContent-Length: 0\r\n\r\n",
        mnemosyne_protocol::DAEMON_INSTANCE_HEADER, Uuid::new_v4(), tok_v1.to_bearer_header_value()
    ).as_bytes()).await.unwrap();
    let mut wrong_response = String::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        wrong_instance.read_to_string(&mut wrong_response),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(wrong_response.starts_with("HTTP/1.1 409"));

    // Even a valid administrator must not stop a replacement instance.
    let mut wrong_stop = TcpStream::connect(addr).await.unwrap();
    wrong_stop.write_all(format!(
        "POST /control/v1/shutdown HTTP/1.1\r\nHost: {addr}\r\n{}: {}\r\nAuthorization: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        mnemosyne_protocol::DAEMON_INSTANCE_HEADER, Uuid::new_v4(), tok_v1.to_bearer_header_value()
    ).as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        wrong_stop.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 409"));
    assert!(!daemon.cancellation_token().is_cancelled());
    assert!(!daemon.paths().runtime_dir.join("shutdown.json").exists());
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    assert_eq!(
        control.status().await.unwrap().1.instance_id,
        daemon.endpoint().instance_id
    );

    // Verify endpoint.json does not contain the secret token
    let raw_ep = fs::read_to_string(&daemon.paths().endpoint_file).expect("read endpoint");
    assert!(!raw_ep.contains(tok_v1.as_hex_str()));

    // 1. Host / Origin / Method / Body-size / Wrong-token negative checks
    let wrong_tok = SecretToken::parse_hex(&"ab".repeat(32)).expect("wrong tok");
    let bad_auth = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::POST,
        path: "/mcp",
        token: &wrong_tok,
        mcp_protocol_version: None,
        body: Some(Bytes::from_static(
            br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )),
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .expect("wrong token http");
    assert_eq!(bad_auth.status, 401);

    let get_mcp = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::GET,
        path: "/mcp",
        token: &tok_v1,
        mcp_protocol_version: None,
        body: None,
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .expect("GET /mcp");
    assert_eq!(get_mcp.status, 405);

    let oversize = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::POST,
        path: "/mcp",
        token: &tok_v1,
        mcp_protocol_version: None,
        body: Some(Bytes::from(vec![b'x'; 8192])),
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .expect("oversize POST /mcp");
    assert_eq!(oversize.status, 413);

    // Raw socket check for Host: localhost:<port> (403) and Origin: null (403)
    for raw_req in [
        format!(
            "GET /control/v1/status HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
            addr.port(),
            tok_v1.to_bearer_header_value()
        ),
        format!(
            "GET /control/v1/status HTTP/1.1\r\nHost: {addr}\r\nOrigin: null\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
            tok_v1.to_bearer_header_value()
        ),
    ] {
        let mut s = TcpStream::connect(addr).await.expect("connect");
        s.write_all(raw_req.as_bytes()).await.expect("write");
        let mut buf = vec![0_u8; 512];
        let n = tokio::io::AsyncReadExt::read(&mut s, &mut buf)
            .await
            .expect("read");
        let head = String::from_utf8_lossy(&buf[..n]);
        assert!(
            head.starts_with("HTTP/1.1 403"),
            "expected 403 response, got: {head}"
        );
    }

    // 2. Credential Rotation: old token immediately fails with 401; ControlClient reloads v2 automatically
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let rot = control.rotate_token().await.expect("rotate token");
    assert_eq!(rot.credential_generation, 2);

    let stale_tok_resp = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::GET,
        path: "/control/v1/status",
        token: &tok_v1,
        mcp_protocol_version: None,
        body: None,
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .expect("old token call");
    assert_eq!(
        stale_tok_resp.status, 401,
        "rotated-out token must immediately fail with 401"
    );

    let (_, status_v2) = control
        .status()
        .await
        .expect("ControlClient loads rotated v2 token");
    assert_eq!(status_v2.credential_generation, 2);

    // Revocation invalidates the old credential and stops HTTP acceptance.
    let (tok_v2, _) = creds.load(None).expect("load v2");
    control.revoke_token().await.expect("revoke token");

    let revoked_resp = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::GET,
        path: "/control/v1/status",
        token: &tok_v2,
        mcp_protocol_version: None,
        body: None,
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await;
    assert!(daemon.cancellation_token().is_cancelled());
    if let Ok(response) = revoked_resp {
        assert_eq!(response.status, 401);
    }

    let err_after_revoke = control
        .status()
        .await
        .expect_err("status after revoke must fail");
    assert_eq!(err_after_revoke.code(), ErrorCode::Unauthenticated);

    daemon.shutdown().await.expect("shutdown");
}

async fn credential_post(
    daemon: &RunningDaemon,
    action: &str,
    token: &SecretToken,
) -> (u16, String) {
    try_credential_post(daemon, action, token).await.unwrap()
}

async fn try_credential_post(
    daemon: &RunningDaemon,
    action: &str,
    token: &SecretToken,
) -> Result<(u16, String), UpstreamCallError> {
    let res = send_loopback_http_once(LoopbackRequest {
        addr: daemon.endpoint().http_addr,
        method: Method::POST,
        path: &format!("/control/v1/token/{action}"),
        token,
        mcp_protocol_version: None,
        body: None,
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await?;
    Ok((res.status, String::from_utf8(res.body).unwrap()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_generation_can_authorize_at_most_one_concurrent_credential_change() {
    let temp = TempDirGuard::new("credential-race");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let credentials = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly);
    let old = credentials.load(None).unwrap().0;
    let (rotation, revocation) = tokio::join!(
        try_credential_post(&daemon, "rotate", &old),
        try_credential_post(&daemon, "revoke", &old)
    );
    assert_eq!(
        [&rotation, &revocation]
            .iter()
            .filter(|result| result.as_ref().is_ok_and(|(status, _)| *status == 200))
            .count(),
        1
    );
    let endpoint = mnemosyne_platform::read_endpoint_checked(daemon.paths()).unwrap();
    assert_eq!(endpoint.credential_generation, 2);
    assert_eq!(
        endpoint.credential_revoked,
        matches!(revocation, Ok((200, _)))
    );
    assert_eq!(
        daemon.cancellation_token().is_cancelled(),
        endpoint.credential_revoked
    );
    if endpoint.credential_revoked {
        if let Ok((status, _)) = try_credential_post(&daemon, "rotate", &old).await {
            assert_eq!(status, 401);
        }
    } else {
        assert_eq!(credential_post(&daemon, "rotate", &old).await.0, 401);
    }
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credential_failures_distinguish_persistence_publication_and_revocation() {
    let temp = TempDirGuard::new("credential-failure");
    let config = DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon = RunningDaemon::start(config.clone()).await.unwrap();
    let credentials = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly);
    let old = credentials.load(None).unwrap().0;
    let token_file = &daemon.paths().secret_file;
    fs::remove_file(token_file).unwrap();
    fs::create_dir(token_file).unwrap();
    let (status, message) = credential_post(&daemon, "rotate", &old).await;
    assert_eq!(status, 500);
    assert!(message.contains("live generation unchanged"));
    assert_eq!(
        mnemosyne_platform::read_endpoint_checked(daemon.paths())
            .unwrap()
            .credential_generation,
        1
    );
    fs::remove_dir(token_file).unwrap();

    let endpoint_file = &daemon.paths().endpoint_file;
    let discovery = fs::read(endpoint_file).unwrap();
    fs::write(endpoint_file, "invalid discovery metadata").unwrap();
    let (status, message) = credential_post(&daemon, "rotate", &old).await;
    assert_eq!(status, 500);
    assert!(message.contains("persisted and active; endpoint publication failed"));
    assert_eq!(credential_post(&daemon, "rotate", &old).await.0, 401);
    fs::write(endpoint_file, discovery).unwrap();
    let active_token = credentials.load(None).unwrap().0;
    fs::remove_file(token_file).unwrap();
    fs::create_dir(token_file).unwrap();
    let (status, message) = credential_post(&daemon, "revoke", &active_token).await;
    assert_eq!(status, 500);
    assert!(message.contains("revoked in memory; backend deletion failed"));
    assert!(daemon.cancellation_token().is_cancelled());
    if let Ok((status, _)) = try_credential_post(&daemon, "rotate", &active_token).await {
        assert_eq!(status, 401);
    }
    assert!(
        mnemosyne_platform::read_endpoint_checked(daemon.paths())
            .unwrap()
            .credential_revoked
    );
    fs::remove_dir(token_file).unwrap();
    // Even if an inactive backend entry survives a failed deletion, boot persists and uses a fresh token.
    mnemosyne_platform::write_private_file_atomic(token_file, active_token.as_hex_str().as_bytes())
        .unwrap();
    daemon.shutdown().await.unwrap();
    let restarted = RunningDaemon::start(config).await.unwrap();
    assert_eq!(
        credential_post(&restarted, "rotate", &active_token).await.0,
        401
    );
    assert_ne!(credentials.load(None).unwrap().0, active_token);
    restarted.shutdown().await.unwrap();
}

async fn admitted_body(daemon: &RunningDaemon, request: &str, token: &SecretToken) -> TcpStream {
    let addr = daemon.endpoint().http_addr;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let header = format!(
        "{request} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n",
        token.to_bearer_header_value(),
    );
    stream.write_all(header.as_bytes()).await.unwrap();
    let mut response = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&response, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admitted_business_can_finish_but_stale_management_cannot_change_credentials() {
    let temp = TempDirGuard::new("admitted");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        body_read_timeout: Duration::from_secs(5),
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let credentials = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly);
    let old = credentials.load(None).unwrap().0;
    let mut business = admitted_body(&daemon, "GET /control/v1/status", &old).await;
    let mut management = admitted_body(&daemon, "POST /control/v1/token/revoke", &old).await;
    assert_eq!(credential_post(&daemon, "rotate", &old).await.0, 200);
    for (stream, status) in [(&mut business, "200"), (&mut management, "403")] {
        stream.write_all(b"{}").await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
    assert!(
        !mnemosyne_platform::read_endpoint_checked(daemon.paths())
            .unwrap()
            .credential_revoked
    );
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_control_body_takes_a_permit_but_expires_before_dispatch() {
    let temp = TempDirGuard::new("body-limit");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        body_read_timeout: Duration::from_millis(400),
        max_in_flight_requests: 1,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();
    let credentials = CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly);
    let old = credentials.load(None).unwrap().0;
    let mut slow = admitted_body(&daemon, "POST /control/v1/token/revoke", &old).await;
    assert_eq!(credential_post(&daemon, "rotate", &old).await.0, 429);
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(2), slow.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 408"), "{response}");
    assert_eq!(credential_post(&daemon, "rotate", &old).await.0, 200);
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_http_header_timeout_and_tcp_connection_limit_enforced() {
    let temp = TempDirGuard::new("slowloris-connlimit");
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(temp.0.join("d")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        max_connections: 3,
        header_read_timeout: Duration::from_millis(150),
        request_timeout: Duration::from_millis(500),
        ..DaemonConfig::default()
    })
    .await
    .expect("start daemon");

    let addr = daemon.endpoint().http_addr;
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);

    // Open 3 slowloris connections sending incomplete HTTP headers, exhausting max_connections = 3,
    // plus 4 extra burst connections that exceed max_connections!
    let mut held = Vec::new();
    for _ in 0..7 {
        if let Ok(mut stream) = TcpStream::connect(addr).await {
            let _ = stream.write_all(b"POST /mcp HTTP/1.1\r\nHost: slow").await;
            held.push(stream);
        }
    }

    // Give accept loop 40ms to observe connection saturation, then wait past the 150ms header_read_timeout
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        daemon.rejected_connections() >= 1,
        "connections exceeding max_connections=3 must be rejected immediately"
    );

    // Wait for header_read_timeout (150ms) to automatically evict the 3 stalled Slowloris sockets!
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Legitimate client must now succeed immediately without server restart!
    let (_, status) = control
        .status()
        .await
        .expect("daemon must recover automatically after evicting slowloris connections");
    assert!(status.rejected_connections >= 1);

    drop(held);
    daemon.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synthetic_admin_purge_requires_confirmation_and_reports_logical_commit() {
    let temp = TempDirGuard::new("purge-control-fixture");
    let config = DaemonConfig {
        data_dir: Some(temp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon = RunningDaemon::start(config).await.unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let project = control
        .identity(&Admin::CreateProject {
            name: "synthetic purge".to_owned(),
        })
        .await
        .unwrap();
    let project_id: ProjectId = serde_json::from_value(project["project_id"].clone()).unwrap();
    let (principal_id, _, _, agent) = identity_agent(&control, &daemon, 600).await;
    control
        .identity(&Admin::SetGrant {
            principal_id,
            project_id,
            scope: Some(Scope::Write),
        })
        .await
        .unwrap();
    let (status, created) = call_identity_mcp(
        &daemon,
        &agent,
        "memory_write",
        json!({"project_id":project_id, "idempotency_key":"create-fixture", "kind":"working",
            "content":{"title":"Temp marker","body":"synthetic route fixture"}}),
    )
    .await;
    assert_eq!(status, 200);
    let created = tool_value(&created);
    let memory_id = serde_json::from_value(created["memory_id"].clone()).unwrap();
    let (status, deleted) = call_identity_mcp(
        &daemon,
        &agent,
        "memory_soft_delete",
        json!({"project_id":project_id, "memory_id":memory_id, "expected_revision":1,
            "idempotency_key":"delete-fixture", "reason":"synthetic cleanup"}),
    )
    .await;
    assert_eq!(status, 200);
    let revision = serde_json::from_value(tool_value(&deleted)["revision"].clone()).unwrap();
    let purge = |confirm, synthetic_data| Admin::PurgeMemory {
        project_id,
        memory_id,
        expected_revision: revision,
        write_generation: 0,
        confirm,
        synthetic_data,
    };
    assert_eq!(
        identity_http(
            &daemon,
            &agent,
            "/control/v1/identity",
            json!(purge(true, true))
        )
        .await
        .status,
        403
    );
    assert!(control.identity(&purge(false, true)).await.is_err());
    assert!(control.identity(&purge(true, false)).await.is_err());
    let lookup = Admin::MemoryPurgeStatus {
        project_id,
        memory_id,
    };
    assert!(control.identity(&lookup).await.unwrap()["tombstone"].is_null());
    let erased = control.identity(&purge(true, true)).await.unwrap();
    assert_eq!(erased["logical_state"], "purged");
    assert_eq!(erased["wal"], "truncated");
    assert_eq!(
        erased["external_backup_or_device_erasure"],
        "not_guaranteed"
    );
    let looked_up = control.identity(&lookup).await.unwrap();
    assert_eq!(looked_up["tombstone"], erased["tombstone"]);
    assert_eq!(looked_up["wal"], "not_checked");
    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clock_recovery_uses_existing_admin_control_and_is_readable_after_restart() {
    let temp = TempDirGuard::new("clock-control-history");
    let config = DaemonConfig {
        data_dir: Some(temp.0.join("data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon = RunningDaemon::start(config.clone()).await.unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let (_, _, _, old_agent_token) = identity_agent(&control, &daemon, 600).await;
    let fixture_db = daemon.paths().db_file.clone();
    daemon.shutdown().await.unwrap();

    // Prepare a historical, test-only database while the Daemon is stopped.
    // This does not change the host wall clock or use an existing user's data.
    let (fixture, _) =
        mnemosyne_storage::StorageWorker::open(mnemosyne_storage::StorageConfig::new(fixture_db))
            .unwrap();
    fixture.handle().write_tx(|tx| {
        tx.execute_batch(
            "UPDATE security_clock SET last_accepted_ms = last_accepted_ms - 7776000000;
             UPDATE identity_agent_credentials
             SET issued_at_ms = issued_at_ms - 7776000000, expires_at_ms = expires_at_ms - 7776000000;",
        ).map_err(|err| mnemosyne_storage::StorageError::Io(err.to_string()))
    }).await.unwrap();
    fixture.shutdown().await.unwrap();

    let daemon = RunningDaemon::start(config.clone()).await.unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let preview = control
        .identity(&Admin::ClockRecoveryPreview)
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(preview["recovery_id"].clone()).unwrap();
    assert_ne!(preview["previous_floor_utc"], preview["proposed_utc"]);
    assert!(
        control
            .identity(&Admin::ClockRecoveryCommit {
                recovery_id: id,
                confirm: false
            })
            .await
            .is_err()
    );
    let response = control
        .identity(&Admin::ClockRecoveryCommit {
            recovery_id: id,
            confirm: true,
        })
        .await
        .unwrap();
    assert_eq!(response["write_generation"], 1);
    assert_eq!(response["revoked_agents"], 1);
    assert_eq!(
        control
            .identity(&Admin::ClockRecoveryStatus {
                recovery_id: Some(id)
            })
            .await
            .unwrap()["recovery"],
        response
    );
    assert_eq!(
        call_identity_mcp(&daemon, &old_agent_token, "daemon_health", json!({}))
            .await
            .0,
        401
    );
    daemon.shutdown().await.unwrap();

    let daemon = RunningDaemon::start(config).await.unwrap();
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    assert_eq!(
        control
            .identity(&Admin::ClockRecoveryStatus {
                recovery_id: Some(id)
            })
            .await
            .unwrap()["recovery"],
        response
    );
    assert!(
        control
            .identity(&Admin::ClockRecoveryCommit {
                recovery_id: id,
                confirm: true
            })
            .await
            .is_err()
    );
    let (_, _, _, fresh_token) = identity_agent(&control, &daemon, 600).await;
    assert_eq!(
        call_identity_mcp(&daemon, &fresh_token, "daemon_health", json!({}))
            .await
            .0,
        200
    );
    daemon.shutdown().await.unwrap();
}

#[path = "support/phase1c3_evidence_checkpoint.rs"]
mod phase1c3_evidence_checkpoint;

#[path = "support/project_list.rs"]
mod project_list;
