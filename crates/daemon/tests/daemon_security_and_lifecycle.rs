use std::{env, fs, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_bridge::{ControlClient, LoopbackRequest, send_loopback_http_once};
use mnemosyne_daemon::{DaemonConfig, DaemonError, RunningDaemon};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, SecretToken, ensure_private_dir,
    loosen_permissions_for_testing, write_endpoint_atomic,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
    ENDPOINT_SCHEMA_VERSION, EndpointMetadata, ErrorCode,
};
use tokio::{io::AsyncWriteExt, net::TcpStream};
use uuid::Uuid;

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
async fn stale_endpoint_takeover_singleton_enforcement_and_multi_datadir_isolation() {
    let temp = TempDirGuard::new("lifecycle");
    let dir_a = temp.0.join("dir_a");
    let rt_a = dir_a.join("runtime");
    ensure_private_dir(&dir_a).expect("dir_a");
    ensure_private_dir(&rt_a).expect("rt_a");

    // Seed a stale endpoint.json from a simulated crashed process (dead port, no OS lock held)
    let stale_id = Uuid::new_v4();
    let stale_ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
        instance_id: stale_id,
        pid: 999_999,
        http_addr: "127.0.0.1:9".parse().expect("addr"),
        mcp_path: DEFAULT_MCP_PATH.to_owned(),
        control_path: DEFAULT_CONTROL_PATH.to_owned(),
        started_at_unix_ms: 1,
        credential_backend: CredentialBackendKind::ProtectedSecretFile,
        credential_generation: 1,
    };
    write_endpoint_atomic(&rt_a.join("endpoint.json"), &stale_ep).expect("seed stale endpoint");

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

    // 3. Credential Revocation: revokes credential and rejects subsequent requests with Unauthenticated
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
    .await
    .expect("revoked token call");
    assert_eq!(revoked_resp.status, 401);

    let err_after_revoke = control
        .status()
        .await
        .expect_err("status after revoke must fail");
    assert_eq!(err_after_revoke.code(), ErrorCode::Unauthenticated);

    daemon.shutdown().await.expect("shutdown");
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
