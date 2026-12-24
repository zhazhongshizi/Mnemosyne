use std::{env, fs, path::PathBuf, thread, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_bridge::{ControlClient, LoopbackRequest, send_loopback_http_once};
use mnemosyne_daemon::{DaemonConfig, RunningDaemon};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, ENV_AUTH_TOKEN_VAR, SecretToken, ensure_private_dir,
};
use mnemosyne_protocol::daily_readers::*;
use mnemosyne_protocol::{
    DAEMON_INSTANCE_HEADER, ErrorCode, ErrorEnvelope,
    daily_reader::{
        DAILY_READER_CONTROL_PATH, DAILY_READER_VERSION, DAILY_REISSUE_CONTROL_PATH,
        DAILY_REISSUE_VERSION, DailyReaderCredentialKind, DailyReaderRequest, DailyReaderResponse,
        DailyReaderStatus, DailyReissuePhase, DailyReissueRequest, DailyReissueResponse,
        MAX_DAILY_READER_REQUEST_BYTES, MAX_DAILY_REISSUE_REQUEST_BYTES, ReissueDbState,
        encode_delivery_binding_input,
    },
    identity::{
        AdminIdentityRequest as Admin, CredentialId, PrincipalId, ProjectId, Scope, WorkspaceId,
        WorkspaceLocation,
    },
};
use mnemosyne_storage::workspace_proof_hex;
use serde_json::json;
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
        let dir = env::temp_dir().join(format!("mnem-daemon-e3c-{label}-{}", Uuid::new_v4()));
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

fn sha256_lower_hex(input: &[u8]) -> String {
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
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

async fn send_bound(
    daemon: &RunningDaemon,
    token: &SecretToken,
    instance: Option<Uuid>,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> (u16, Vec<u8>) {
    let addr = daemon.endpoint().http_addr;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\n",
        token.to_bearer_header_value()
    );
    if let Some(id) = instance {
        head.push_str(&format!("{DAEMON_INSTANCE_HEADER}: {id}\r\n"));
    }
    head.push_str(&format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let mut raw = head.into_bytes();
    raw.extend_from_slice(&body);
    let mut stream = TcpStream::connect(addr).await.expect("connect loopback");
    stream.write_all(&raw).await.expect("write HTTP request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read HTTP reply");
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let status: u16 = String::from_utf8_lossy(&buf[..sep])
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .expect("parse HTTP status");
    (status, buf[sep + 4..].to_vec())
}

#[tokio::test]
async fn daily_reader_and_reissue_control_security_and_online_roundtrip() {
    reader_roundtrip(AddCase::Normal).await;
}

#[tokio::test]
async fn add_rechecks_subject_history_before_writing_either_journal_or_slot() {
    reader_roundtrip(AddCase::StaleSubject).await;
}

#[tokio::test]
async fn add_rechecks_commit_proof_before_writing_either_journal_or_slot() {
    reader_roundtrip(AddCase::WrongProof).await;
}

#[derive(Clone, Copy)]
enum AddCase {
    Normal,
    StaleSubject,
    WrongProof,
}

async fn reader_roundtrip(case: AddCase) {
    let _env_guard = ENV_MUTEX.lock().await;
    // SAFETY: serialized under ENV_MUTEX for this test only.
    unsafe {
        env::remove_var(ENV_AUTH_TOKEN_VAR);
    }

    let root = TempDirGuard::new("control");
    let data_dir = root.0.join("data");
    let runtime_dir = root.0.join("runtime");
    let ws_dir = root.0.join("workspace");
    ensure_private_dir(&ws_dir).unwrap();
    let ws_location = WorkspaceLocation {
        path: ws_dir.to_str().unwrap().to_owned(),
        wsl: None,
    };
    let canonical_ws = mnemosyne_platform::workspace::canonical_workspace(&ws_location).unwrap();
    let ws_canon = canonical_ws.path;
    let ws_key = canonical_ws.object_key;

    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(data_dir),
        runtime_dir: Some(runtime_dir),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..Default::default()
    })
    .await
    .unwrap();

    let ep = daemon.endpoint().clone();
    let paths = daemon.paths().clone();
    let (admin_token, _) = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .load(Some(ep.credential_backend))
        .unwrap();
    let ctl = ControlClient::new(paths.clone(), CredentialPolicy::ProtectedFileOnly);

    let proj_val = ctl
        .identity(&Admin::CreateProject {
            name: "ctrl-e3c".into(),
        })
        .await
        .unwrap();
    let project_id: ProjectId = serde_json::from_value(proj_val["project_id"].clone()).unwrap();
    let ws_val = ctl
        .identity(&Admin::RegisterWorkspace {
            project_id,
            location: ws_location,
        })
        .await
        .unwrap();
    let workspace_id: WorkspaceId = serde_json::from_value(ws_val["workspace_id"].clone()).unwrap();
    let agent_val = ctl.identity(&Admin::CreateAgent).await.unwrap();
    let principal_id: PrincipalId =
        serde_json::from_value(agent_val["principal_id"].clone()).unwrap();
    ctl.identity(&Admin::SetGrant {
        principal_id,
        project_id,
        scope: Some(Scope::Read),
    })
    .await
    .unwrap();
    let issued = ctl
        .identity(&Admin::IssueCredential {
            principal_id,
            ttl_seconds: 1200,
        })
        .await
        .unwrap();
    let old_cred: CredentialId = serde_json::from_value(issued["credential_id"].clone()).unwrap();
    let agent_token =
        CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, old_cred)
            .load_agent(old_cred)
            .unwrap();

    let delivery_binding = sha256_lower_hex(
        &encode_delivery_binding_input(project_id.0, workspace_id.0, principal_id.0, &ws_key)
            .unwrap(),
    );
    let make_proof = |req_id: Uuid| {
        workspace_proof_hex(req_id, project_id.0, workspace_id.0, &ws_canon, &ws_key).unwrap()
    };

    // 1) Security guards: ordinary agent bearer MUST receive 403 pre-auth on BOTH routes!
    for path in [
        DAILY_READER_CONTROL_PATH,
        DAILY_REISSUE_CONTROL_PATH,
        QUERY_PATH,
        MANAGE_PATH,
    ] {
        let (status, body) = send_bound(
            &daemon,
            &agent_token,
            Some(ep.instance_id),
            Method::POST,
            path,
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(status, 403, "agent must get 403 on {path}");
        let env: ErrorEnvelope = serde_json::from_slice(&body).unwrap();
        assert_eq!(env.code, ErrorCode::Forbidden);
    }

    // 2) Body size limits, positional array rejection, future version unsupported, missing header!
    for (path, max_len) in [
        (QUERY_PATH, MAX_REQUEST_BYTES),
        (MANAGE_PATH, MAX_REQUEST_BYTES),
        (DAILY_READER_CONTROL_PATH, MAX_DAILY_READER_REQUEST_BYTES),
        (DAILY_REISSUE_CONTROL_PATH, MAX_DAILY_REISSUE_REQUEST_BYTES),
    ] {
        let (st_big, _) = send_bound(
            &daemon,
            &admin_token,
            Some(ep.instance_id),
            Method::POST,
            path,
            vec![b' '; max_len + 1],
        )
        .await;
        assert_eq!(st_big, 413, "oversized body on {path}");

        let (st_arr, _) = send_bound(
            &daemon,
            &admin_token,
            Some(ep.instance_id),
            Method::POST,
            path,
            b"[]".to_vec(),
        )
        .await;
        assert_eq!(st_arr, 400, "array body on {path}");

        let (st_future, body_future) = send_bound(
            &daemon,
            &admin_token,
            Some(ep.instance_id),
            Method::POST,
            path,
            json!({"version": 99}).to_string().into_bytes(),
        )
        .await;
        assert_eq!(st_future, 400, "future version on {path}");
        let env: ErrorEnvelope = serde_json::from_slice(&body_future).unwrap();
        assert_eq!(env.code, ErrorCode::Unsupported);

        let (st_no_hdr, _) = send_bound(
            &daemon,
            &admin_token,
            None,
            Method::POST,
            path,
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(st_no_hdr, 400, "missing instance header on {path}");
    }

    // 3) Valid `POST /control/v1/daily-reader` returns Active Legacy reader with remaining time.
    let req_id = Uuid::new_v4();
    let dr_req = DailyReaderRequest {
        version: DAILY_READER_VERSION,
        request_id: req_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        credential_id: old_cred.0,
        workspace_proof: make_proof(req_id),
        delivery_binding: delivery_binding.clone(),
    };
    let (dr_status, dr_body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_READER_CONTROL_PATH,
        serde_json::to_vec(&dr_req).unwrap(),
    )
    .await;
    assert_eq!(dr_status, 200);
    let dr = DailyReaderResponse::decode_and_validate(
        &dr_body,
        req_id,
        ep.instance_id,
        ep.credential_generation,
    )
    .unwrap();
    assert_eq!(dr.facts.status, DailyReaderStatus::Active);
    assert_eq!(dr.facts.credential_kind, DailyReaderCredentialKind::Legacy);
    assert!(dr.facts.reissue_eligible);
    assert!(dr.facts.remaining_ms_at_sample.unwrap() > 1_000_000);

    // 4) Online `POST /control/v1/daily-reissue` Prepare -> Commit -> Status roundtrip!
    let op_id = Uuid::new_v4();
    let prep_req_id = Uuid::new_v4();
    let prep_req = DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Prepare,
        request_id: prep_req_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: None,
        workspace_proof: make_proof(prep_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    };
    let (prep_status, prep_body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_REISSUE_CONTROL_PATH,
        serde_json::to_vec(&prep_req).unwrap(),
    )
    .await;
    assert_eq!(prep_status, 200);
    let prep_resp = DailyReissueResponse::decode_and_validate(
        &prep_body,
        prep_req_id,
        op_id,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Prepare,
    )
    .unwrap();
    assert_eq!(prep_resp.state, ReissueDbState::Prepared);
    assert_eq!(prep_resp.approved_ttl_seconds, Some(1200));
    let new_cred_id = prep_resp.new_credential_id;
    assert_ne!(new_cred_id, old_cred.0);

    let commit_req_id = Uuid::new_v4();
    let commit_req = DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Commit,
        request_id: commit_req_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new_cred_id),
        workspace_proof: make_proof(commit_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    };
    let (commit_status, commit_body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_REISSUE_CONTROL_PATH,
        serde_json::to_vec(&commit_req).unwrap(),
    )
    .await;
    assert_eq!(commit_status, 200);
    let commit_resp = DailyReissueResponse::decode_and_validate(
        &commit_body,
        commit_req_id,
        op_id,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Commit,
    )
    .unwrap();
    assert_eq!(commit_resp.state, ReissueDbState::Committed);

    let st_req_id = Uuid::new_v4();
    let st_req = DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Status,
        request_id: st_req_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new_cred_id),
        workspace_proof: make_proof(st_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: false,
    };
    let (st_status, st_body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_REISSUE_CONTROL_PATH,
        serde_json::to_vec(&st_req).unwrap(),
    )
    .await;
    assert_eq!(st_status, 200);
    let st_resp = DailyReissueResponse::decode_and_validate(
        &st_body,
        st_req_id,
        op_id,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Status,
    )
    .unwrap();
    assert_eq!(st_resp.state, ReissueDbState::Committed);
    assert_eq!(st_resp.old_revoked, Some(true));
    assert_eq!(st_resp.new_status, Some(DailyReaderStatus::Active));

    // CleanupUncommitted on Committed MUST return 409 Conflict!
    let bad_cleanup_id = Uuid::new_v4();
    let bad_cleanup = DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::CleanupUncommitted,
        request_id: bad_cleanup_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new_cred_id),
        workspace_proof: make_proof(bad_cleanup_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    };
    let (bad_status, _) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_REISSUE_CONTROL_PATH,
        serde_json::to_vec(&bad_cleanup).unwrap(),
    )
    .await;
    assert_eq!(bad_status, 409);

    // Check `daily-reader` on new scoped_reader -> Active + ScopedReader!
    let check_req_id = Uuid::new_v4();
    let check_req = DailyReaderRequest {
        version: DAILY_READER_VERSION,
        request_id: check_req_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        credential_id: new_cred_id,
        workspace_proof: make_proof(check_req_id),
        delivery_binding,
    };
    let (check_status, check_body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        DAILY_READER_CONTROL_PATH,
        serde_json::to_vec(&check_req).unwrap(),
    )
    .await;
    assert_eq!(check_status, 200);
    let checked = DailyReaderResponse::decode_and_validate(
        &check_body,
        check_req_id,
        ep.instance_id,
        ep.credential_generation,
    )
    .unwrap();
    assert_eq!(checked.facts.status, DailyReaderStatus::Active);
    assert_eq!(
        checked.facts.credential_kind,
        DailyReaderCredentialKind::ScopedReader
    );

    // Old token rejected by MCP (401); new token succeeds!
    let new_token = CredentialManager::for_agent(
        &paths,
        CredentialPolicy::ProtectedFileOnly,
        CredentialId(new_cred_id),
    )
    .load_agent(CredentialId(new_cred_id))
    .unwrap();
    let old_mcp = send_loopback_http_once(LoopbackRequest {
        addr: ep.http_addr,
        method: Method::POST,
        path: &ep.mcp_path,
        token: &agent_token,
        mcp_protocol_version: Some("2025-11-25"),
        body: Some(Bytes::from_static(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"old","version":"1"}}}"#,
        )),
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .unwrap();
    assert_eq!(old_mcp.status, 401);

    let new_mcp = send_loopback_http_once(LoopbackRequest {
        addr: ep.http_addr,
        method: Method::POST,
        path: &ep.mcp_path,
        token: &new_token,
        mcp_protocol_version: Some("2025-11-25"),
        body: Some(Bytes::from_static(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"new","version":"1"}}}"#,
        )),
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(2),
    })
    .await
    .unwrap();
    assert_eq!(new_mcp.status, 200);

    // Extend the same scoped fixture. The old endpoint remains a singleton.
    let reader = ReaderMember {
        principal_id: principal_id.0,
        credential_id: new_cred_id,
        delivery_binding: check_req.delivery_binding,
    };
    let mut readers = ReaderSet {
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        members: vec![reader],
    };
    let second: Uuid = serde_json::from_value(
        ctl.identity(&Admin::CreateAgent).await.unwrap()["principal_id"].clone(),
    )
    .unwrap();
    let binding = sha256_lower_hex(
        &encode_delivery_binding_input(project_id.0, workspace_id.0, second, &ws_key).unwrap(),
    );
    let change = ReaderChange {
        readers: readers.clone(),
        principal_id: second,
        operation_id: Uuid::new_v4(),
        action: ReaderAction::Add {
            delivery_binding: binding.clone(),
            requested_ttl_seconds: 600,
        },
        phase: DailyReissuePhase::Prepare,
        old_credential_id: None,
        new_credential_id: None,
        confirm: false,
    };
    let send_proved = async |input: ReaderChange, expected: u16, wrong_proof: bool| {
        let request_id = Uuid::new_v4();
        let req = ReaderRequest {
            version: VERSION,
            request_id,
            expected_instance: ep.instance_id,
            expected_generation: ep.credential_generation,
            workspace_proof: make_proof(if wrong_proof {
                Uuid::new_v4()
            } else {
                request_id
            }),
            input,
        };
        let (status, raw) = send_bound(
            &daemon,
            &admin_token,
            Some(ep.instance_id),
            Method::POST,
            MANAGE_PATH,
            serde_json::to_vec(&req).unwrap(),
        )
        .await;
        assert_eq!(status, expected);
        if status != 200 {
            return None;
        }
        let res: ReaderResponse<ReaderChange, ReaderChangeResult> =
            decode(&raw, MAX_RESPONSE_BYTES).unwrap();
        assert_eq!(res.request, req);
        assert!(res.result.matches(&req.input));
        Some(res.result)
    };
    let send = async |input: ReaderChange, expected: u16| send_proved(input, expected, false).await;
    use DailyReissuePhase as Phase;
    let commit = |q: &ReaderChange, r: ReaderChangeResult| ReaderChange {
        phase: Phase::Commit,
        old_credential_id: Some(r.old_credential_id),
        new_credential_id: r.new_credential_id,
        confirm: true,
        ..q.clone()
    };
    let status = |q: &ReaderChange| ReaderChange {
        phase: Phase::Status,
        confirm: false,
        ..q.clone()
    };
    let cleanup = |q: &ReaderChange| ReaderChange {
        phase: Phase::CleanupUncommitted,
        ..q.clone()
    };
    let p = send(change.clone(), 200).await.unwrap();
    let add = commit(&change, p);
    assert_eq!(
        send(status(&add), 200).await.unwrap().state,
        ReissueDbState::Prepared
    );
    if !matches!(case, AddCase::Normal) {
        // Ordinary issuance and revocation leave no extra open credential.
        // The history alone disqualifies the subject from first enrollment.
        if matches!(case, AddCase::StaleSubject) {
            let issued = ctl
                .identity(&Admin::IssueCredential {
                    principal_id: PrincipalId(second),
                    ttl_seconds: 600,
                })
                .await
                .unwrap();
            ctl.identity(&Admin::RevokeCredential {
                credential_id: serde_json::from_value(issued["credential_id"].clone()).unwrap(),
            })
            .await
            .unwrap();
        }
        let history = async || {
            ctl.identity(&Admin::ListAgentCredentials {
                principal_id: PrincipalId(second),
                after_credential_id: None,
            })
            .await
            .unwrap()
        };
        let before = history().await;
        let untouched = async || {
            for id in [
                add.old_credential_id.unwrap(),
                add.new_credential_id.unwrap(),
            ] {
                let info = ctl
                    .identity(&Admin::AgentIssuanceStatus {
                        credential_id: CredentialId(id),
                    })
                    .await
                    .unwrap();
                assert_eq!(info["state"], "unknown", "unexpected issuance journal");
                assert!(
                    !paths
                        .data_dir
                        .join("agent-credentials")
                        .join(format!("{id}.token"))
                        .try_exists()
                        .unwrap()
                );
            }
            assert_eq!(history().await, before);
        };
        send_proved(add.clone(), 409, matches!(case, AddCase::WrongProof)).await;
        untouched().await;
        assert_eq!(
            send(status(&add), 200).await.unwrap().state,
            ReissueDbState::Prepared
        );
        assert_eq!(
            send(cleanup(&add), 200).await.unwrap().state,
            ReissueDbState::NotStarted
        );
        send(add.clone(), 409).await;
        assert_eq!(
            send(status(&add), 200).await.unwrap().state,
            ReissueDbState::NotStarted
        );
        untouched().await;
        daemon.shutdown().await.unwrap();
        return;
    }
    let mut mismatch = add.clone();
    mismatch.new_credential_id = Some(Uuid::new_v4());
    send(mismatch, 409).await;
    let done = send(add.clone(), 200).await.unwrap();
    send(add.clone(), 409).await;
    assert_eq!(send(status(&add), 200).await.unwrap(), done);
    send(cleanup(&add), 409).await;
    readers.members.push(ReaderMember {
        principal_id: second,
        credential_id: done.new_credential_id.unwrap(),
        delivery_binding: binding,
    });
    let request_id = Uuid::new_v4();
    let req = ReaderRequest {
        version: VERSION,
        request_id,
        expected_instance: ep.instance_id,
        expected_generation: ep.credential_generation,
        workspace_proof: make_proof(request_id),
        input: readers.clone(),
    };
    let (code, body) = send_bound(
        &daemon,
        &admin_token,
        Some(ep.instance_id),
        Method::POST,
        QUERY_PATH,
        serde_json::to_vec(&req).unwrap(),
    )
    .await;
    assert_eq!(code, 200);
    let observed: ReaderResponse<ReaderSet, ReaderSetFacts> =
        decode(&body, MAX_RESPONSE_BYTES).unwrap();
    assert_eq!(observed.request, req);
    assert!(observed.result.admitted && observed.result.matches(&readers));
    let mut remove = ReaderChange {
        readers,
        operation_id: Uuid::new_v4(),
        action: ReaderAction::Remove {
            expected_auth_version: done.auth_version.unwrap(),
        },
        ..change
    };
    let first = commit(&remove, send(remove.clone(), 200).await.unwrap());
    send(cleanup(&first), 200).await;
    send(first, 409).await;
    remove.operation_id = Uuid::new_v4();
    let second_remove = commit(&remove, send(remove.clone(), 200).await.unwrap());
    let mut wrong_order = second_remove.clone();
    wrong_order.readers.members.reverse();
    send(wrong_order, 409).await;
    let result = send(second_remove.clone(), 200).await.unwrap();
    assert_eq!(send(status(&second_remove), 200).await.unwrap(), result);
    assert_eq!(result.state, ReissueDbState::Committed);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn e3c_reissue_status_is_readonly_cleanup_fences_late_commit_and_isolates_ops() {
    let _guard = ENV_MUTEX.lock().await;
    let dir = TempDirGuard::new("fencing-ownership");
    let data_dir = dir.0.join("data");
    let runtime_dir = dir.0.join("runtime");
    let ws_dir = dir.0.join("workspace");
    ensure_private_dir(&data_dir).unwrap();
    ensure_private_dir(&runtime_dir).unwrap();
    ensure_private_dir(&ws_dir).unwrap();

    let ws_location = WorkspaceLocation {
        path: ws_dir.to_string_lossy().into_owned(),
        wsl: None,
    };
    let canonical_ws = mnemosyne_platform::workspace::canonical_workspace(&ws_location).unwrap();
    let ws_canon = canonical_ws.path;
    let ws_key = canonical_ws.object_key;

    let foreign_principal_cred = CredentialId(Uuid::new_v4());
    let foreign_backend_cred = CredentialId(Uuid::new_v4());
    let (paths, principal_id, project_id, workspace_id, old_cred) = {
        let daemon_boot = RunningDaemon::start(DaemonConfig {
            data_dir: Some(data_dir.clone()),
            runtime_dir: Some(runtime_dir.clone()),
            credential_policy: CredentialPolicy::ProtectedFileOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        let paths = daemon_boot.paths().clone();
        let ctl = ControlClient::new(paths.clone(), CredentialPolicy::ProtectedFileOnly);
        let proj_val = ctl
            .identity(&Admin::CreateProject {
                name: "e3c-fencing".into(),
            })
            .await
            .unwrap();
        let project_id: ProjectId = serde_json::from_value(proj_val["project_id"].clone()).unwrap();
        let ws_val = ctl
            .identity(&Admin::RegisterWorkspace {
                project_id,
                location: ws_location,
            })
            .await
            .unwrap();
        let workspace_id: WorkspaceId =
            serde_json::from_value(ws_val["workspace_id"].clone()).unwrap();
        let agent_val = ctl.identity(&Admin::CreateAgent).await.unwrap();
        let principal_id: PrincipalId =
            serde_json::from_value(agent_val["principal_id"].clone()).unwrap();
        ctl.identity(&Admin::SetGrant {
            principal_id,
            project_id,
            scope: Some(Scope::Read),
        })
        .await
        .unwrap();
        let issued = ctl
            .identity(&Admin::IssueCredential {
                principal_id,
                ttl_seconds: 3600,
            })
            .await
            .unwrap();
        let old_cred: CredentialId =
            serde_json::from_value(issued["credential_id"].clone()).unwrap();
        daemon_boot.shutdown().await.unwrap();
        (paths, principal_id, project_id, workspace_id, old_cred)
    };

    // Start Daemon and exercise Prepare / Status / CleanupUncommitted / late Commit!
    let daemon = RunningDaemon::start(DaemonConfig {
        data_dir: Some(data_dir.clone()),
        runtime_dir: Some(runtime_dir.clone()),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..Default::default()
    })
    .await
    .unwrap();
    let ep = daemon.endpoint().clone();
    let (admin_token, _) = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .load(Some(ep.credential_backend))
        .unwrap();

    let delivery_binding = sha256_lower_hex(
        &encode_delivery_binding_input(project_id.0, workspace_id.0, principal_id.0, &ws_key)
            .unwrap(),
    );
    let make_proof = |req_id: Uuid| {
        workspace_proof_hex(req_id, project_id.0, workspace_id.0, &ws_canon, &ws_key).unwrap()
    };
    let send_reissue = |req: &DailyReissueRequest| {
        let body = serde_json::to_vec(req).unwrap();
        send_bound(
            &daemon,
            &admin_token,
            Some(ep.instance_id),
            Method::POST,
            DAILY_REISSUE_CONTROL_PATH,
            body,
        )
    };

    // 1) Prepare(op1) -> Status(op1) MUST report Prepared purely read-only (twice!)
    let op1 = Uuid::new_v4();
    let r1 = Uuid::new_v4();
    let (st, body) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Prepare,
        request_id: r1,
        operation_id: op1,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: None,
        workspace_proof: make_proof(r1),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(st, 200);
    let prep1 = DailyReissueResponse::decode_and_validate(
        &body,
        r1,
        op1,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Prepare,
    )
    .unwrap();
    assert_eq!(prep1.state, ReissueDbState::Prepared);
    let new1 = prep1.new_credential_id;

    for _ in 0..2 {
        let rs = Uuid::new_v4();
        let (st_s, body_s) = send_reissue(&DailyReissueRequest {
            version: DAILY_REISSUE_VERSION,
            phase: DailyReissuePhase::Status,
            request_id: rs,
            operation_id: op1,
            expected_instance: ep.instance_id,
            expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
            project_id: project_id.0,
            workspace_id: workspace_id.0,
            principal_id: principal_id.0,
            old_credential_id: old_cred.0,
            new_credential_id: Some(new1),
            workspace_proof: make_proof(rs),
            delivery_binding: delivery_binding.clone(),
            requested_ttl_seconds: None,
            confirm: false,
        })
        .await;
        assert_eq!(st_s, 200);
        let resp_s = DailyReissueResponse::decode_and_validate(
            &body_s,
            rs,
            op1,
            ep.instance_id,
            ep.credential_generation,
            DailyReissuePhase::Status,
        )
        .unwrap();
        assert_eq!(resp_s.state, ReissueDbState::Prepared);
    }

    // 2) CleanupUncommitted(op1) MUST fence op1; late Commit(op1) MUST return 409 Conflict!
    let rc = Uuid::new_v4();
    let (st_cl, body_cl) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::CleanupUncommitted,
        request_id: rc,
        operation_id: op1,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new1),
        workspace_proof: make_proof(rc),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(st_cl, 200);
    let cl_resp = DailyReissueResponse::decode_and_validate(
        &body_cl,
        rc,
        op1,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::CleanupUncommitted,
    )
    .unwrap();
    assert!(matches!(
        cl_resp.state,
        ReissueDbState::NotStarted | ReissueDbState::UncommittedCleaned
    ));

    let late_id = Uuid::new_v4();
    let (st_late, _) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Commit,
        request_id: late_id,
        operation_id: op1,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new1),
        workspace_proof: make_proof(late_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(
        st_late, 409,
        "aborted op1 late Commit MUST be rejected 409!"
    );

    // 3) Unrelated Prepare(op2) MUST NOT be disturbed by Status/CleanupUncommitted of another op!
    let op2 = Uuid::new_v4();
    let r2 = Uuid::new_v4();
    let (st2, body2) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Prepare,
        request_id: r2,
        operation_id: op2,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: None,
        workspace_proof: make_proof(r2),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(st2, 200);
    let prep2 = DailyReissueResponse::decode_and_validate(
        &body2,
        r2,
        op2,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Prepare,
    )
    .unwrap();
    let new2 = prep2.new_credential_id;

    // CleanupUncommitted for an unrelated operation MUST NOT fence op2!
    let other_op = Uuid::new_v4();
    let r_other = Uuid::new_v4();
    let (st_other, _) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::CleanupUncommitted,
        request_id: r_other,
        operation_id: other_op,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(Uuid::new_v4()),
        workspace_proof: make_proof(r_other),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(st_other, 200);

    // op2 is STILL Prepared and commits cleanly with 200 OK!
    let rc2 = Uuid::new_v4();
    let (st_c2, body_c2) = send_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Commit,
        request_id: rc2,
        operation_id: op2,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: project_id.0,
        workspace_id: workspace_id.0,
        principal_id: principal_id.0,
        old_credential_id: old_cred.0,
        new_credential_id: Some(new2),
        workspace_proof: make_proof(rc2),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    })
    .await;
    assert_eq!(st_c2, 200);
    let c2 = DailyReissueResponse::decode_and_validate(
        &body_c2,
        rc2,
        op2,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Commit,
    )
    .unwrap();
    assert_eq!(c2.state, ReissueDbState::Committed);
    daemon.shutdown().await.unwrap();

    // 4) Seed two foreign `incomplete` rows in `identity_agent_issuances` (other principal +
    //    `os_keyring` backend) and dummy `.token` files on disk, restart Daemon, and verify
    //    `CleanupUncommitted` refuses with 409 Conflict AND NEVER deletes either unowned slot!
    {
        let (worker, _) = mnemosyne_storage::StorageWorker::open(
            mnemosyne_storage::StorageConfig::new(&paths.db_file),
        )
        .unwrap();
        let storage = worker.handle();
        let admin = storage.initialize_admin_principal().await.unwrap();
        let (other_principal, _) = storage.create_agent(admin).await.unwrap();
        storage
            .begin_agent_issuance(mnemosyne_storage::AgentIssuancePlan {
                admin,
                principal: other_principal,
                credential: foreign_principal_cred,
                backend: mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile,
                data_dir_id: paths.data_dir_id.clone(),
                ttl_seconds: 1200,
            })
            .await
            .unwrap();
        storage
            .begin_agent_issuance(mnemosyne_storage::AgentIssuancePlan {
                admin,
                principal: principal_id,
                credential: foreign_backend_cred,
                backend: mnemosyne_protocol::CredentialBackendKind::OsKeyring,
                data_dir_id: paths.data_dir_id.clone(),
                ttl_seconds: 1200,
            })
            .await
            .unwrap();
        worker.shutdown().await.unwrap();
    }
    let foreign_slot_1 = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{}.token", foreign_principal_cred.0));
    let foreign_slot_2 = paths
        .data_dir
        .join("agent-credentials")
        .join(format!("{}.token", foreign_backend_cred.0));
    mnemosyne_platform::write_private_file_atomic(&foreign_slot_1, b"foreign-slot-1").unwrap();
    mnemosyne_platform::write_private_file_atomic(&foreign_slot_2, b"foreign-slot-2").unwrap();

    let daemon2 = RunningDaemon::start(DaemonConfig {
        data_dir: Some(data_dir),
        runtime_dir: Some(runtime_dir),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..Default::default()
    })
    .await
    .unwrap();
    let ep2 = daemon2.endpoint().clone();
    let (admin_token2, _) = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .load(Some(ep2.credential_backend))
        .unwrap();

    for (foreign_id, slot_path) in [
        (foreign_principal_cred.0, &foreign_slot_1),
        (foreign_backend_cred.0, &foreign_slot_2),
    ] {
        let rf = Uuid::new_v4();
        let req = DailyReissueRequest {
            version: DAILY_REISSUE_VERSION,
            phase: DailyReissuePhase::CleanupUncommitted,
            request_id: rf,
            operation_id: Uuid::new_v4(),
            expected_instance: ep2.instance_id,
            expected_generation: std::num::NonZeroU64::new(ep2.credential_generation).unwrap(),
            project_id: project_id.0,
            workspace_id: workspace_id.0,
            principal_id: principal_id.0,
            old_credential_id: new2,
            new_credential_id: Some(foreign_id),
            workspace_proof: make_proof(rf),
            delivery_binding: delivery_binding.clone(),
            requested_ttl_seconds: None,
            confirm: true,
        };
        let (st_f, _) = send_bound(
            &daemon2,
            &admin_token2,
            Some(ep2.instance_id),
            Method::POST,
            DAILY_REISSUE_CONTROL_PATH,
            serde_json::to_vec(&req).unwrap(),
        )
        .await;
        assert_eq!(st_f, 409, "foreign issuance cleanup MUST return 409!");
        assert!(slot_path.exists(), "foreign slot file MUST NOT be deleted!");
    }

    daemon2.shutdown().await.unwrap();
}
