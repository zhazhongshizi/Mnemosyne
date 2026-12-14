use std::{env, fs, path::PathBuf, thread, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_bridge::{ControlClient, LoopbackRequest, send_loopback_http_once};
use mnemosyne_daemon::{DaemonConfig, RunningDaemon};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, ENV_AUTH_TOKEN_VAR, SecretToken, ensure_private_dir,
};
use mnemosyne_protocol::{
    DAEMON_INSTANCE_HEADER, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH, DaemonStatusPayload, ErrorCode,
    ErrorEnvelope,
    identity::{
        AdminIdentityRequest as Admin, CredentialId, PrincipalId, ProjectId, Scope, WorkspaceId,
        WorkspaceLocation,
    },
    overview::{
        MAX_OVERVIEW_REQUEST_BYTES, MAX_OVERVIEW_RESPONSE_BYTES, OVERVIEW_VERSION,
        OverviewClockState, OverviewGrantState, OverviewOtherGrants, OverviewPermitState,
        OverviewProjectState, OverviewProtectionState, OverviewResponse, OverviewSubjectState,
        OverviewWorkspaceState, encode_workspace_proof_input,
    },
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Mutex,
};
use uuid::Uuid;

static ENV_MUTEX: Mutex<()> = Mutex::const_new(());

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let dir = env::temp_dir().join(format!("mnem-daemon-overview-{label}-{}", Uuid::new_v4()));
        ensure_private_dir(&dir).expect("create isolated temp dir");
        Self(fs::canonicalize(dir).expect("canonicalize temp dir"))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for attempt in 0..5_u64 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(15 * (attempt + 1)));
        }
    }
}

fn sha256_hex_test(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64) * 8;
    let mut padded = input.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

async fn send_raw_http(addr: std::net::SocketAddr, raw_request: &[u8]) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect loopback");
    stream
        .write_all(raw_request)
        .await
        .expect("write raw HTTP request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read HTTP reply");
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = String::from_utf8_lossy(&buf[..sep]).into_owned();
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("parse HTTP status");
    (status, head, buf[sep + 4..].to_vec())
}

async fn send_overview_bound(
    daemon: &RunningDaemon,
    token: &SecretToken,
    instance: Option<Uuid>,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> (u16, String, Vec<u8>) {
    let addr = daemon.endpoint().http_addr;
    let payload = body.unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\n",
        token.to_bearer_header_value()
    );
    if let Some(id) = instance {
        head.push_str(&format!("{DAEMON_INSTANCE_HEADER}: {id}\r\n"));
    }
    if !payload.is_empty() || method == Method::POST {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut raw = head.into_bytes();
    raw.extend_from_slice(&payload);
    send_raw_http(addr, &raw).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overview_route_enforces_headers_body_cap_agent_pre_auth_rejection_and_zero_echo() {
    let _env_guard = ENV_MUTEX.lock().await;
    let temp = TempDirGuard::new("security");
    let data_dir = temp.0.join("data");
    let runtime_dir = temp.0.join("runtime");
    let ws_dir = temp.0.join("workspace");
    fs::create_dir(&ws_dir).unwrap();

    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(data_dir),
        runtime_dir: Some(runtime_dir),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        max_request_body_bytes: 32 * 1024,
        ..DaemonConfig::default()
    })
    .await
    .unwrap();

    let instance_id = daemon.endpoint().instance_id;
    let addr = daemon.endpoint().http_addr;
    let control = ControlClient::new(daemon.paths().clone(), CredentialPolicy::ProtectedFileOnly);
    let (admin_token, _) =
        CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly)
            .load(Some(
                mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile,
            ))
            .unwrap();

    // 1. Verify `/control/v1/status` advertises `overview_v1: true` and keeps 32 KiB body limit.
    let (status_code, _, status_body) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::GET,
        &format!("{DEFAULT_CONTROL_PATH}/status"),
        Some(vec![b' '; 4096]),
    )
    .await;
    assert_eq!(status_code, 200);
    let status_payload: DaemonStatusPayload = serde_json::from_slice(&status_body).unwrap();
    assert!(status_payload.capabilities.overview_v1);
    assert!(status_payload.capabilities.singleton_daemon);
    assert!(status_payload.capabilities.project_write_permits_v1);

    // 2. Verify MCP `tools/list` never exposes `overview`.
    let tools_list = send_loopback_http_once(LoopbackRequest {
        addr,
        method: Method::POST,
        path: DEFAULT_MCP_PATH,
        token: &admin_token,
        mcp_protocol_version: Some("2025-11-25"),
        body: Some(Bytes::from(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
        )),
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .unwrap();
    assert_eq!(tools_list.status, 200);
    let tools_json: Value = serde_json::from_slice(&tools_list.body).unwrap();
    let tool_names: Vec<&str> = tools_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(!tool_names.iter().any(|name| name.contains("overview")));

    // 3. Create synthetic project, registered workspace, and active Agent credential.
    let project_val = control
        .identity(&Admin::CreateProject {
            name: "SENTINEL_PROJECT_NAME_DO_NOT_ECHO".to_owned(),
        })
        .await
        .unwrap();
    let project_id: ProjectId = serde_json::from_value(project_val["project_id"].clone()).unwrap();

    let ws_location = WorkspaceLocation {
        path: ws_dir.to_str().unwrap().to_owned(),
        wsl: None,
    };
    let canonical_ws = mnemosyne_platform::workspace::canonical_workspace(&ws_location).unwrap();
    let ws_val = control
        .identity(&Admin::RegisterWorkspace {
            project_id,
            location: ws_location,
        })
        .await
        .unwrap();
    let workspace_id: WorkspaceId = serde_json::from_value(ws_val["workspace_id"].clone()).unwrap();
    let canonical_path = canonical_ws.path;
    let object_key = canonical_ws.object_key;

    let agent_val = control.identity(&Admin::CreateAgent).await.unwrap();
    let principal_id: PrincipalId =
        serde_json::from_value(agent_val["principal_id"].clone()).unwrap();
    control
        .identity(&Admin::SetGrant {
            principal_id,
            project_id,
            scope: Some(Scope::Write),
        })
        .await
        .unwrap();
    let issued = control
        .identity(&Admin::IssueCredential {
            principal_id,
            ttl_seconds: 600,
        })
        .await
        .unwrap();
    let credential_id: CredentialId =
        serde_json::from_value(issued["credential_id"].clone()).unwrap();
    let active_agent_token = CredentialManager::for_agent(
        daemon.paths(),
        CredentialPolicy::ProtectedFileOnly,
        credential_id,
    )
    .load_agent(credential_id)
    .unwrap();
    let forged_agent_token = SecretToken::generate_agent().unwrap();

    let clock_before = control
        .identity(&Admin::ProjectWriteProtectionStatus {
            project_id,
            principal_id: Some(principal_id),
            permit_id: None,
            issue_request_id: None,
        })
        .await
        .unwrap()["last_accepted_ms"]
        .as_i64()
        .unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;

    let make_valid_body = |req_id: Uuid, generation: u64, proof: String| {
        serde_json::to_vec(&json!({
            "version": OVERVIEW_VERSION,
            "request_id": req_id,
            "expected_instance": instance_id,
            "expected_generation": generation,
            "project_id": project_id.0,
            "workspace_id": workspace_id.0,
            "principal_id": principal_id.0,
            "workspace_proof": proof,
        }))
        .unwrap()
    };

    // 4. Ordinary Agent bearers (active AND unissued) MUST return 403 BEFORE `authenticate_agent`,
    //    leaving `security_clock.last_accepted_ms` completely untouched!
    for agent_tok in [&active_agent_token, &forged_agent_token] {
        let (status, head, body) = send_overview_bound(
            &daemon,
            agent_tok,
            Some(instance_id),
            Method::POST,
            "/control/v1/overview",
            Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
        )
        .await;
        assert_eq!(status, 403);
        assert!(
            !head
                .to_ascii_lowercase()
                .contains(&format!("{DAEMON_INSTANCE_HEADER}:"))
        );
        let env: ErrorEnvelope = serde_json::from_slice(&body).unwrap();
        assert_eq!(env.code, ErrorCode::Forbidden);
    }

    let clock_after_agent_rejects = control
        .identity(&Admin::ProjectWriteProtectionStatus {
            project_id,
            principal_id: Some(principal_id),
            permit_id: None,
            issue_request_id: None,
        })
        .await
        .unwrap()["last_accepted_ms"]
        .as_i64()
        .unwrap();
    assert_eq!(
        clock_after_agent_rejects, clock_before,
        "rejecting ordinary Agent bearer on /control/v1/overview must not touch security_clock"
    );

    // 5. Raw HTTP header, method, URI query, and 2048-byte body limit enforcement.
    let auth_line = format!("Authorization: Bearer {}", admin_token.as_hex_str());
    let inst_line = format!("{DAEMON_INSTANCE_HEADER}: {instance_id}");

    // Origin header -> 403
    let (code, _, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\nOrigin: null\r\n{auth_line}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 403);

    // Disallowed Host (`localhost:<port>`) -> 403
    let (code, _, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: localhost:{}\r\n{auth_line}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            addr.port()
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 403);

    // Duplicate Host -> 403
    let (code, _, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\nHost: {addr}\r\n{auth_line}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 403);

    // Missing Authorization -> 401 with instance header
    let (code, head, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 401);
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("{DAEMON_INSTANCE_HEADER}: {instance_id}"))
    );

    // Duplicate Authorization -> 401
    let (code, _, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\n{auth_line}\r\n{auth_line}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 401);

    // Missing x-mnemosyne-instance -> 400
    let (missing_inst_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        None,
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
    )
    .await;
    assert_eq!(missing_inst_status, 400);

    // Wrong x-mnemosyne-instance -> 409
    let (wrong_inst_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(Uuid::new_v4()),
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
    )
    .await;
    assert_eq!(wrong_inst_status, 409);

    // Duplicate x-mnemosyne-instance -> 409
    let (code, _, _) = send_raw_http(
        addr,
        format!(
            "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\n{auth_line}\r\n{inst_line}\r\n{inst_line}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(code, 409);

    // GET /control/v1/overview -> 405
    let (wrong_method_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::GET,
        "/control/v1/overview",
        None,
    )
    .await;
    assert_eq!(wrong_method_status, 405);

    // Query string on /control/v1/overview -> 400
    let (with_query_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview?extra=1",
        Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
    )
    .await;
    assert_eq!(with_query_status, 400);

    // Body > 2048 bytes -> 413 enforced at `security_guard` even though max_request_body_bytes is 32 KiB.
    let oversized = vec![b' '; MAX_OVERVIEW_REQUEST_BYTES + 1];
    let (too_large_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(oversized),
    )
    .await;
    assert_eq!(too_large_status, 413);

    // 6. Strict body validation, version negotiation, and zero sentinel echo.
    let sentinel = "SENTINEL_HTTP_BODY_SECRET_8842";
    for (bad_payload, expected_code) in [
        (
            serde_json::to_vec(&json!([
                OVERVIEW_VERSION,
                Uuid::new_v4(),
                instance_id,
                1,
                project_id.0,
                workspace_id.0,
                principal_id.0,
                "a".repeat(64)
            ]))
            .unwrap(),
            ErrorCode::InvalidArgument,
        ),
        (br#"{"version":2}"#.to_vec(), ErrorCode::Unsupported),
        (
            serde_json::to_vec(&json!({
                "version": 2,
                "request_id": Uuid::new_v4(),
                "expected_instance": instance_id,
                "expected_generation": 1,
                "project_id": project_id.0,
                "workspace_id": workspace_id.0,
                "principal_id": principal_id.0,
                "workspace_proof": "a".repeat(64),
            }))
            .unwrap(),
            ErrorCode::Unsupported,
        ),
        (
            br#"{"version":2,"dup":1,"dup":2}"#.to_vec(),
            ErrorCode::InvalidArgument,
        ),
        (
            format!(r#"{{"version":1,"unknown":"{sentinel}"}}"#).into_bytes(),
            ErrorCode::InvalidArgument,
        ),
        (
            format!("not-json-{sentinel}").into_bytes(),
            ErrorCode::InvalidArgument,
        ),
    ] {
        let (resp_status, _, resp_body) = send_overview_bound(
            &daemon,
            &admin_token,
            Some(instance_id),
            Method::POST,
            "/control/v1/overview",
            Some(bad_payload),
        )
        .await;
        assert_eq!(resp_status, 400);
        let body_text = String::from_utf8_lossy(&resp_body);
        assert!(
            !body_text.contains(sentinel),
            "HTTP error body leaked input sentinel: {body_text}"
        );
        let env: ErrorEnvelope = serde_json::from_slice(&resp_body).unwrap();
        assert_eq!(env.code, expected_code);
    }

    // 7. Valid request with exact `workspace_proof` -> 200 OK, `workspace: Matched`, zero clock advance!
    let req_id = Uuid::new_v4();
    let proof_bytes = encode_workspace_proof_input(
        req_id,
        project_id.0,
        workspace_id.0,
        &canonical_path,
        &object_key,
    )
    .unwrap();
    let valid_proof = sha256_hex_test(&proof_bytes);
    let (ok_status, _, ok_body) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(req_id, 1, valid_proof)),
    )
    .await;
    assert_eq!(ok_status, 200);
    assert!(ok_body.len() <= MAX_OVERVIEW_RESPONSE_BYTES);
    let ok_text = String::from_utf8_lossy(&ok_body);
    assert!(!ok_text.contains("SENTINEL_PROJECT_NAME_DO_NOT_ECHO"));
    assert!(!ok_text.contains(ws_dir.to_str().unwrap()));
    assert!(!ok_text.contains(&credential_id.0.to_string()));

    let decoded = OverviewResponse::decode_and_validate(&ok_body, req_id, instance_id, 1).unwrap();
    assert_eq!(decoded.facts.project, OverviewProjectState::Registered);
    assert_eq!(decoded.facts.workspace, OverviewWorkspaceState::Matched);
    assert_eq!(decoded.facts.subject, OverviewSubjectState::Agent);
    assert_eq!(decoded.facts.grant, OverviewGrantState::Write);
    assert_eq!(decoded.facts.other_grants, OverviewOtherGrants::No);
    assert_eq!(decoded.facts.protection, OverviewProtectionState::Disabled);
    assert_eq!(decoded.facts.clock, OverviewClockState::Available);
    assert_eq!(
        decoded.facts.permit.as_ref().unwrap().state,
        OverviewPermitState::NotApplicable
    );

    let clock_after_overview = control
        .identity(&Admin::ProjectWriteProtectionStatus {
            project_id,
            principal_id: Some(principal_id),
            permit_id: None,
            issue_request_id: None,
        })
        .await
        .unwrap()["last_accepted_ms"]
        .as_i64()
        .unwrap();
    assert_eq!(
        clock_after_overview, clock_before,
        "read-only /control/v1/overview must not advance security_clock.last_accepted_ms"
    );

    // 8. Admin token rotation invalidates generation 1 (401) and rejects stale expected_generation (409).
    let rotated = control.rotate_token().await.unwrap();
    assert_eq!(rotated.credential_generation, 2);
    let (admin_gen2, _) =
        CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly)
            .load(Some(
                mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile,
            ))
            .unwrap();

    let (stale_bearer_status, _, _) = send_overview_bound(
        &daemon,
        &admin_token,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
    )
    .await;
    assert_eq!(stale_bearer_status, 401);

    let (stale_expected_gen_status, _, _) = send_overview_bound(
        &daemon,
        &admin_gen2,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(Uuid::new_v4(), 1, "a".repeat(64))),
    )
    .await;
    assert_eq!(stale_expected_gen_status, 409);

    let (wrong_expected_inst_status, _, _) = send_overview_bound(
        &daemon,
        &admin_gen2,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(
            serde_json::to_vec(&json!({
                "version": OVERVIEW_VERSION,
                "request_id": Uuid::new_v4(),
                "expected_instance": Uuid::new_v4(),
                "expected_generation": 2,
                "project_id": project_id.0,
                "workspace_id": workspace_id.0,
                "principal_id": principal_id.0,
                "workspace_proof": "a".repeat(64),
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(wrong_expected_inst_status, 409);

    let gen2_req_id = Uuid::new_v4();
    let (gen2_status, _, gen2_body) = send_overview_bound(
        &daemon,
        &admin_gen2,
        Some(instance_id),
        Method::POST,
        "/control/v1/overview",
        Some(make_valid_body(gen2_req_id, 2, "a".repeat(64))),
    )
    .await;
    assert_eq!(gen2_status, 200);
    let decoded_gen2 =
        OverviewResponse::decode_and_validate(&gen2_body, gen2_req_id, instance_id, 2).unwrap();
    assert_eq!(
        decoded_gen2.facts.workspace,
        OverviewWorkspaceState::Mismatch
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overview_route_rejects_env_override_and_bounds_in_flight_timeout_and_shutdown() {
    // Part A: EnvOverride daemon rejects `/control/v1/overview` with 400 / UNSUPPORTED.
    {
        let _env_guard = ENV_MUTEX.lock().await;
        let temp = TempDirGuard::new("env-override");
        let env_token_hex = "9".repeat(64);
        // SAFETY: serialized within this test binary by `ENV_MUTEX`.
        unsafe {
            env::set_var(ENV_AUTH_TOKEN_VAR, &env_token_hex);
        }
        let daemon_res = RunningDaemon::start(DaemonConfig {
            data_dir: Some(temp.0.join("data")),
            runtime_dir: Some(temp.0.join("runtime")),
            credential_policy: CredentialPolicy::AutoSafe,
            ..DaemonConfig::default()
        })
        .await;
        unsafe {
            env::remove_var(ENV_AUTH_TOKEN_VAR);
        }
        let daemon = daemon_res.unwrap();
        let instance_id = daemon.endpoint().instance_id;
        let token = SecretToken::parse_hex(&env_token_hex).unwrap();
        let (resp_status, _, resp_body) = send_overview_bound(
            &daemon,
            &token,
            Some(instance_id),
            Method::POST,
            "/control/v1/overview",
            Some(
                serde_json::to_vec(&json!({
                    "version": OVERVIEW_VERSION,
                    "request_id": Uuid::new_v4(),
                    "expected_instance": instance_id,
                    "expected_generation": 1,
                    "project_id": Uuid::new_v4(),
                    "workspace_id": Uuid::new_v4(),
                    "principal_id": Uuid::new_v4(),
                    "workspace_proof": "b".repeat(64),
                }))
                .unwrap(),
            ),
        )
        .await;
        assert_eq!(resp_status, 400);
        let env_err: ErrorEnvelope = serde_json::from_slice(&resp_body).unwrap();
        assert_eq!(env_err.code, ErrorCode::Unsupported);
        daemon.shutdown().await.unwrap();
    }

    // Part B: `max_in_flight_requests = 1` returns 429 while another authenticated request holds
    //         the single permit during body read.
    {
        let _env_guard = ENV_MUTEX.lock().await;
        let temp = TempDirGuard::new("in-flight");
        let daemon = RunningDaemon::start(DaemonConfig {
            data_dir: Some(temp.0.join("data")),
            runtime_dir: Some(temp.0.join("runtime")),
            credential_policy: CredentialPolicy::ProtectedFileOnly,
            max_in_flight_requests: 1,
            body_read_timeout: Duration::from_millis(600),
            ..DaemonConfig::default()
        })
        .await
        .unwrap();
        let instance_id = daemon.endpoint().instance_id;
        let addr = daemon.endpoint().http_addr;
        let (admin_token, _) =
            CredentialManager::new(daemon.paths(), CredentialPolicy::ProtectedFileOnly)
                .load(Some(
                    mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile,
                ))
                .unwrap();

        // Hold the sole `in_flight` permit by opening a raw POST that sends headers + partial body.
        let mut holder = TcpStream::connect(addr).await.unwrap();
        holder
            .write_all(
                format!(
                    "POST /control/v1/overview HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\n{DAEMON_INSTANCE_HEADER}: {instance_id}\r\nContent-Length: 128\r\n\r\n{{",
                    admin_token.as_hex_str()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let (saturated_status, _, saturated_body) = send_overview_bound(
            &daemon,
            &admin_token,
            Some(instance_id),
            Method::POST,
            "/control/v1/overview",
            Some(
                serde_json::to_vec(&json!({
                    "version": OVERVIEW_VERSION,
                    "request_id": Uuid::new_v4(),
                    "expected_instance": instance_id,
                    "expected_generation": 1,
                    "project_id": Uuid::new_v4(),
                    "workspace_id": Uuid::new_v4(),
                    "principal_id": Uuid::new_v4(),
                    "workspace_proof": "c".repeat(64),
                }))
                .unwrap(),
            ),
        )
        .await;
        assert_eq!(saturated_status, 429);
        let env_err: ErrorEnvelope = serde_json::from_slice(&saturated_body).unwrap();
        assert_eq!(env_err.code, ErrorCode::RateLimited);

        // Let the slow body time out -> 408!
        let mut holder_reply = Vec::new();
        holder.read_to_end(&mut holder_reply).await.unwrap();
        let holder_head = String::from_utf8_lossy(&holder_reply);
        assert!(
            holder_head.starts_with("HTTP/1.1 408"),
            "expected 408 on stalled body read, got: {holder_head}"
        );

        daemon.shutdown().await.unwrap();
    }
}
