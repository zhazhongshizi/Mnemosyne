use std::io::Write as _;

use super::*;

fn run_overview_raw(
    extra_env: Option<(&str, &str)>,
    raw_args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut cmd = Command::new(bin_path());
    cmd.args(raw_args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some((k, v)) = extra_env {
        cmd.env(k, v);
    } else {
        cmd.env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
    }
    let mut child = cmd.spawn().expect("spawn mnemosyne overview");
    if let Some(bytes) = stdin_bytes
        && let Some(mut pipe) = child.stdin.take()
    {
        let _ = pipe.write_all(bytes);
    }
    let out = child.wait_with_output().expect("wait mnemosyne overview");
    (out.status.code().unwrap_or(-1), out.stdout, out.stderr)
}

fn run_overview_json_query(query: &Value) -> (i32, Value, String) {
    let payload = serde_json::to_vec(query).unwrap();
    let (code, stdout, stderr) =
        run_overview_raw(None, &["--json", "overview", "--stdin"], Some(&payload));
    assert!(
        stderr.is_empty(),
        "overview --json must not write to stderr: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(
        stdout.len() <= 12 * 1024,
        "overview --json exceeded 12 KiB: {}",
        stdout.len()
    );
    assert_eq!(
        stdout.last().copied(),
        Some(b'\n'),
        "overview --json must end with LF"
    );
    assert_eq!(
        stdout.iter().filter(|&&b| b == b'\n').count(),
        1,
        "overview --json must emit exactly one single-line JSON object"
    );
    let parsed: Value = serde_json::from_slice(&stdout).expect("parse overview JSON output");
    let (_, human_out, human_err) =
        run_overview_raw(None, &["overview", "--stdin"], Some(&payload));
    assert!(
        human_err.is_empty(),
        "overview human output must not write to stderr: {}",
        String::from_utf8_lossy(&human_err)
    );
    let human = String::from_utf8(human_out).expect("human output is UTF-8");
    assert!(human.contains("仅为采样，不是授权或提交凭证"));
    (code, parsed, human)
}

fn snapshot_non_db_tree(root: &Path) -> Vec<(String, String, Vec<u8>)> {
    fn visit(base: &Path, dir: &Path, acc: &mut Vec<(String, String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel.contains("mnemosyne.sqlite3") {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            let key = mnemosyne_platform::workspace::managed_key(&path, meta.is_dir())
                .unwrap_or_else(|_| "unmanaged".to_owned());
            if meta.is_dir() {
                acc.push((rel, key, Vec::new()));
                visit(base, &path, acc);
            } else {
                acc.push((rel, key, fs::read(&path).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    if root.exists() {
        visit(root, root, &mut out);
    }
    out
}

#[test]
fn overview_cli_enforces_strict_argv_stdin_bounds_timeouts_and_zero_sentinel_echo() {
    let sentinel = "SENTINEL_CLI_SECRET_7731";

    // 1. `overview --help` displays help normally and exits 0.
    let (help_code, help_out, help_err) = run_overview_raw(None, &["overview", "--help"], None);
    assert_eq!(help_code, 0);
    assert!(help_err.is_empty());
    assert!(String::from_utf8_lossy(&help_out).contains("--stdin"));

    // 2. Forbidden / malformed CLI arguments exit 2 with fixed report and zero echo.
    let bad_argvs: &[&[&str]] = &[
        &["--json", "overview"],
        &["--data-dir", sentinel, "--json", "overview", "--stdin"],
        &["--runtime-dir", sentinel, "--json", "overview", "--stdin"],
        &[
            "--credential-backend",
            "auto",
            "--json",
            "overview",
            "--stdin",
        ],
        &[
            "--credential-backend",
            "file",
            "--json",
            "overview",
            "--stdin",
        ],
        &[
            "--credential-backend",
            "os-keyring",
            "--json",
            "overview",
            "--stdin",
        ],
        &["--json", "--json", "overview", "--stdin"],
        &["--json", "overview", "--stdin", "--stdin"],
        &["--bad-flag", sentinel, "--json", "overview"],
        &["--json", "overview", "--stdin", "--bad-flag", sentinel],
        &["--json", "--stdin"],
    ];
    for argv in bad_argvs {
        let (code, stdout, stderr) = run_overview_raw(None, argv, Some(b"{}"));
        assert_eq!(code, 2, "argv={argv:?}");
        assert!(
            stderr.is_empty(),
            "argv={argv:?} wrote stderr: {}",
            String::from_utf8_lossy(&stderr)
        );
        let text = String::from_utf8(stdout).unwrap();
        assert!(!text.contains(sentinel), "argv={argv:?} leaked sentinel");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["result"], "invalid");
        assert_eq!(parsed["reasons"], json!(["invalid_input"]));
        assert!(parsed["server"].is_null() && parsed["local"].is_null());
    }

    // Human mode invalid argv also exits 2 without stderr or sentinel leakage.
    let (h_code, h_out, h_err) = run_overview_raw(
        None,
        &["--data-dir", sentinel, "overview", "--stdin"],
        Some(b"{}"),
    );
    assert_eq!(h_code, 2);
    assert!(h_err.is_empty());
    let h_text = String::from_utf8(h_out).unwrap();
    assert!(!h_text.contains(sentinel));
    assert!(h_text.contains("invalid_input"));

    // Other subcommands keep their own parser error routing (`status --summary --stdin` -> targeted).
    let (t_code, t_out, t_err) =
        run_overview_raw(None, &["--json", "status", "--summary", "--stdin"], None);
    assert_eq!(t_code, 2);
    assert!(t_err.is_empty());
    let t_json: Value = serde_json::from_slice(&t_out).unwrap();
    assert_eq!(t_json["state"], "invalid_arguments");

    // 3. E.1 file-only commands continue to reject `--credential-backend os-keyring`.
    let temp = TempDirGuard::new("e1-os-keyring-reject");
    let base = fs::canonicalize(&temp.0).unwrap();
    let d = base.join("data");
    let r = base.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let fake_id = Uuid::new_v4().to_string();
    for e1_args in [
        vec!["status", "--summary", "--expect-instance", &fake_id],
        vec!["stop", "--expect-instance", &fake_id],
        vec!["start", "--checked", "--init-empty"],
    ] {
        let mut argv = vec![
            "--data-dir",
            d.to_str().unwrap(),
            "--runtime-dir",
            r.to_str().unwrap(),
            "--credential-backend",
            "os-keyring",
            "--json",
        ];
        argv.extend(e1_args.iter().copied());
        let (code, stdout, _) = run_overview_raw(None, &argv, None);
        assert_ne!(code, 0, "E.1 command must reject os-keyring: {e1_args:?}");
        let v: Value = serde_json::from_slice(&stdout).unwrap();
        assert_ne!(v["state"], "running");
        assert_ne!(v["state"], "ready");
    }

    // 4. Malformed stdin payloads (duplicate keys, nulls, unknown/token fields, trailing objects,
    //    invalid UUIDs, non-UTF8) all exit 2 with zero sentinel echo.
    let valid_u = "018f3b2c-4d5e-7a8b-9c0d-1e2f3a4b5c6d";
    let d_json = serde_json::to_string(d.to_str().unwrap()).unwrap();
    let r_json = serde_json::to_string(r.to_str().unwrap()).unwrap();
    let bad_stdins: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0xff, 0xfe, 0xfd],
        // Valid field values in declaration order must still require named keys.
        serde_json::to_vec(&json!([1,d,r,"file",valid_u,valid_u,valid_u,base,valid_u])).unwrap(),
        format!(r#"{{"broken":"{sentinel}""#).into_bytes(),
        format!(
            r#"{{"version":1,"version":1,"data_dir":{d_json},"runtime_dir":{r_json},"backend":"file","expected_instance":"{valid_u}","project_id":"{valid_u}","workspace_id":"{valid_u}","workspace_root":{d_json},"principal_id":"{valid_u}"}}"#
        )
        .into_bytes(),
        format!(
            r#"{{"version":1,"data_dir":{d_json},"runtime_dir":{r_json},"backend":"file","expected_instance":null,"project_id":"{valid_u}","workspace_id":"{valid_u}","workspace_root":{d_json},"principal_id":"{valid_u}"}}"#
        )
        .into_bytes(),
        format!(
            r#"{{"version":1,"data_dir":{d_json},"runtime_dir":{r_json},"backend":"file","expected_instance":"{valid_u}","project_id":"{valid_u}","workspace_id":"{valid_u}","workspace_root":{d_json},"principal_id":"{valid_u}","token":"{sentinel}"}}"#
        )
        .into_bytes(),
        format!(
            r#"{{"version":1,"data_dir":{d_json},"runtime_dir":{r_json},"backend":"file","expected_instance":"{valid_u}","project_id":"{valid_u}","workspace_id":"{valid_u}","workspace_root":{d_json},"principal_id":"{valid_u}"}}{{}}"#
        )
        .into_bytes(),
    ];
    for raw in &bad_stdins {
        let (code, stdout, stderr) =
            run_overview_raw(None, &["--json", "overview", "--stdin"], Some(raw));
        assert_eq!(code, 2);
        assert!(stderr.is_empty());
        let text = String::from_utf8(stdout).unwrap();
        assert!(!text.contains(sentinel));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["result"], "invalid");
        assert_eq!(v["reasons"], json!(["invalid_input"]));
    }

    // 5. Reading the 32769th byte on stdin rejects immediately even before pipe EOF.
    {
        let mut child = Command::new(bin_path())
            .args(["--json", "overview", "--stdin"])
            .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(&vec![b' '; 32_769]).unwrap();
        pipe.flush().unwrap();
        let out = child.wait_with_output().unwrap();
        drop(pipe);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stderr.is_empty());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["reasons"], json!(["invalid_input"]));
    }

    // 6. Stalled non-terminal stdin pipe without EOF times out promptly (~1s) without hanging.
    {
        let started = std::time::Instant::now();
        let mut child = Command::new(bin_path())
            .args(["--json", "overview", "--stdin"])
            .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(b"{").unwrap();
        pipe.flush().unwrap();
        let out = child.wait_with_output().unwrap();
        let elapsed = started.elapsed();
        drop(pipe);
        assert!(
            elapsed < Duration::from_secs(4),
            "stalled stdin took too long to exit: {elapsed:?}"
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stderr.is_empty());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["result"], "unavailable");
        assert_eq!(v["reasons"], json!(["timeout"]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overview_end_to_end_covers_projects_grants_permits_deliveries_and_zero_persistent_mutation()
 {
    use mnemosyne_bridge::{LoopbackRequest, send_loopback_http_once};

    let temp = TempDirGuard::new("overview-e2e");
    let base = fs::canonicalize(&temp.0).unwrap();
    let data_dir = base.join("数据 目录");
    let runtime_dir = base.join("运行 基址");
    let ws_a = base.join("测试 空间 α");
    let ws_b = base.join("测试 空间 β");
    for folder in [&ws_a, &ws_b] {
        fs::create_dir_all(folder).unwrap();
    }

    // Initialize isolated synthetic git repository in `ws_a` with local exclude rules for B deliveries.
    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&ws_a)
        .output()
        .unwrap();
    assert!(git_init.status.success());
    fs::write(
        ws_a.join(".git/info/exclude"),
        "/.codex/config.toml\n/.agents/plugins/mnem-r/\n",
    )
    .unwrap();

    let mut daemon = foreground_daemon(&data_dir, Some(&runtime_dir));
    let instance_id = await_ready(&mut daemon, &data_dir, Some(&runtime_dir)).to_string();

    let admin_id = |args: &[&str], stdin: Option<&[u8]>| -> Value {
        let mut command = vec!["identity"];
        command.extend(args);
        let mut child = cli_command(&data_dir, Some(&runtime_dir), None, &command)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(bytes) = stdin {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "identity {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let sentinel_name = "同名哨兵项目_SECRET_9912";
    let proj_a = admin_id(&["create-project", sentinel_name], None)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let proj_b = admin_id(&["create-project", sentinel_name], None)["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(proj_a, proj_b);

    let ws_a_id = admin_id(
        &["register-workspace", &proj_a, ws_a.to_str().unwrap()],
        None,
    )["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ws_b_id = admin_id(
        &["register-workspace", &proj_b, ws_b.to_str().unwrap()],
        None,
    )["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let alice = admin_id(&["create-agent"], None)["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob = admin_id(&["create-agent"], None)["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let make_query = |proj: &str, ws_id: &str, root: &Path, principal: &str| {
        json!({
            "version": 1,
            "data_dir": data_dir.to_str().unwrap(),
            "runtime_dir": runtime_dir.to_str().unwrap(),
            "backend": "file",
            "expected_instance": instance_id,
            "project_id": proj,
            "workspace_id": ws_id,
            "workspace_root": root.to_str().unwrap(),
            "principal_id": principal,
        })
    };

    // 1. Missing project / missing subject / cross-project workspace / mismatched directory.
    let random_uuid = Uuid::new_v4().to_string();
    let (code, missing_proj, human_mp) =
        run_overview_json_query(&make_query(&random_uuid, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 3);
    assert_eq!(missing_proj["result"], "partial");
    assert_eq!(missing_proj["reasons"], json!(["project_missing"]));
    assert_eq!(missing_proj["server"]["facts"]["project"], "missing");
    assert_eq!(missing_proj["server"]["facts"]["workspace"], "absent");
    assert!(missing_proj["local"].is_null());
    assert!(!missing_proj.to_string().contains(sentinel_name));
    assert!(!human_mp.contains(sentinel_name));

    let (code, missing_subj, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &random_uuid));
    assert_eq!(code, 3);
    assert_eq!(missing_subj["reasons"], json!(["subject_missing"]));
    assert_eq!(missing_subj["server"]["facts"]["subject"], "missing");
    assert!(missing_subj["local"].is_null());

    let (code, cross_ws, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_b_id, &ws_b, &alice));
    assert_eq!(code, 3);
    assert_eq!(cross_ws["server"]["facts"]["workspace"], "absent");
    assert_eq!(cross_ws["server"]["facts"]["clock"], "unknown");
    assert_eq!(
        cross_ws["reasons"],
        json!(["clock_unknown", "workspace_unverified"])
    );
    assert!(cross_ws["local"].is_null());

    // Before any clock-anchoring security event, repeated `overview` queries must NOT warm up or
    // anchor `SecurityClock` (`clock` remains `"unknown"`, `permit` is `"not_applicable"`).
    for _ in 0..2 {
        let (unanchored_code, unanchored, _) =
            run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
        assert_eq!(unanchored_code, 3);
        assert_eq!(unanchored["server"]["facts"]["clock"], "unknown");
        assert_eq!(
            unanchored["server"]["facts"]["permit"]["state"],
            "not_applicable"
        );
        assert_eq!(unanchored["reasons"], json!(["clock_unknown"]));
    }

    // Anchor the daemon's security clock via an unrelated temporary agent credential issuance so
    // subsequent workspace/grant/delivery observations run with `clock == "available"`.
    let anchor_agent = admin_id(&["create-agent"], None)["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    admin_id(
        &["issue-credential", &anchor_agent, "--ttl-seconds", "600"],
        None,
    );

    let (code, mismatch_ws, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_b, &alice));
    assert_eq!(code, 3);
    assert_eq!(mismatch_ws["server"]["facts"]["workspace"], "mismatch");
    assert_eq!(mismatch_ws["reasons"], json!(["workspace_unverified"]));
    assert!(mismatch_ws["local"].is_null());

    #[cfg(windows)]
    {
        let mounted =
            mnemosyne_platform::windows_path_to_wsl(ws_a.to_str().unwrap(), "/mnt", None).unwrap();
        let wsl_ws = admin_id(
            &[
                "register-workspace",
                &proj_a,
                &mounted,
                "--wsl-distro",
                "Synthetic",
                "--wsl-mount-root",
                "/mnt",
            ],
            None,
        )["workspace_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (code, wsl_rep, _) =
            run_overview_json_query(&make_query(&proj_a, &wsl_ws, &ws_a, &alice));
        assert_eq!(code, 3);
        assert_eq!(wsl_rep["server"]["facts"]["workspace"], "unsupported");
        assert_eq!(wsl_rep["reasons"], json!(["workspace_unverified"]));
        assert!(wsl_rep["local"].is_null());
    }

    // 2. Matched target with no grant, protection disabled, and no receipt -> exit 0 (`complete`),
    //    and `workspace-config.lock` MUST NOT be created!
    let (code, base_ok, _) = run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 0, "{base_ok}");
    assert_eq!(base_ok["result"], "complete");
    assert_eq!(base_ok["reasons"], json!([]));
    assert_eq!(base_ok["server"]["facts"]["grant"], "none");
    assert_eq!(base_ok["server"]["facts"]["other_grants"], "no");
    assert_eq!(base_ok["server"]["facts"]["protection"], "disabled");
    assert_eq!(
        base_ok["server"]["facts"]["permit"]["state"],
        "not_applicable"
    );
    assert_eq!(base_ok["local"]["receipt"], "absent");
    assert!(!data_dir.join("workspace-config.lock").exists());

    // 3. Multi-project grant isolation warning (`other_grants`).
    admin_id(&["grant", &alice, &proj_a, "write"], None);
    admin_id(&["grant", &alice, &proj_b, "read"], None);
    let (code, multi_grant, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 3);
    assert_eq!(multi_grant["server"]["facts"]["grant"], "write");
    assert_eq!(multi_grant["server"]["facts"]["other_grants"], "yes");
    assert_eq!(multi_grant["reasons"], json!(["other_grants"]));
    admin_id(&["remove-grant", &alice, &proj_b], None);

    // 4. Write protection + other principal's open permit hidden as `none_visible` + Alice's permit
    //    consumption down to zero balance.
    admin_id(&["grant", &bob, &proj_a, "write"], None);
    admin_id(
        &["enable-project-write-protection", &proj_a, "--confirm"],
        None,
    );
    let alice_cred =
        admin_id(&["issue-credential", &alice, "--ttl-seconds", "600"], None)["credential_id"]
            .as_str()
            .unwrap()
            .to_owned();
    let bob_cred =
        admin_id(&["issue-credential", &bob, "--ttl-seconds", "600"], None)["credential_id"]
            .as_str()
            .unwrap()
            .to_owned();

    let bob_status = admin_id(
        &[
            "project-write-protection-status",
            &proj_a,
            "--principal-id",
            &bob,
        ],
        None,
    );
    let bob_permit = admin_id(
        &["issue-project-write-permit"],
        Some(
            serde_json::to_vec(&json!({
                "project_id": proj_a,
                "principal_id": bob,
                "credential_id": bob_cred,
                "issue_request_id": Uuid::new_v4(),
                "expected_auth_version": bob_status["grant"]["auth_version"],
                "expected_write_generation": bob_status["write_generation"],
                "ttl_ms": 600_000,
                "run_deadline_ms": bob_status["last_accepted_ms"].as_i64().unwrap() + 600_000,
                "max_writes": 2,
                "max_bytes_per_write": 4096,
                "max_total_bytes": 8192,
                "operations": [{"operation": "memory_write", "max_writes": 2}],
            }))
            .unwrap()
            .as_slice(),
        ),
    );
    let bob_permit_id = bob_permit["permit_id"].as_str().unwrap().to_owned();

    // Querying Alice while Bob holds the open permit reports `none_visible` (exit 0) without leaking Bob!
    let (code, alice_hidden, human_hidden) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 0);
    assert_eq!(
        alice_hidden["server"]["facts"]["permit"]["state"],
        "none_visible"
    );
    assert!(!alice_hidden.to_string().contains(&bob));
    assert!(!alice_hidden.to_string().contains(&bob_permit_id));
    assert!(!human_hidden.contains(&bob));

    admin_id(
        &["revoke-project-write-permit", &proj_a, &bob_permit_id],
        None,
    );

    let alice_status = admin_id(
        &[
            "project-write-protection-status",
            &proj_a,
            "--principal-id",
            &alice,
        ],
        None,
    );
    admin_id(
        &["issue-project-write-permit"],
        Some(
            serde_json::to_vec(&json!({
                "project_id": proj_a,
                "principal_id": alice,
                "credential_id": alice_cred,
                "issue_request_id": Uuid::new_v4(),
                "expected_auth_version": alice_status["grant"]["auth_version"],
                "expected_write_generation": alice_status["write_generation"],
                "ttl_ms": 600_000,
                "run_deadline_ms": alice_status["last_accepted_ms"].as_i64().unwrap() + 600_000,
                "max_writes": 2,
                "max_bytes_per_write": 8192,
                "max_total_bytes": 12288,
                "operations": [
                    {"operation": "memory_write", "max_writes": 1},
                    {"operation": "session_checkpoint", "max_writes": 1}
                ],
            }))
            .unwrap()
            .as_slice(),
        ),
    );

    let paths = resolve_and_prepare_paths(Some(&data_dir), Some(&runtime_dir)).unwrap();
    let endpoint = mnemosyne_platform::read_endpoint_checked(&paths).unwrap();
    let alice_token = CredentialManager::for_agent(
        &paths,
        CredentialPolicy::ProtectedFileOnly,
        CredentialId(Uuid::parse_str(&alice_cred).unwrap()),
    )
    .load_agent(CredentialId(Uuid::parse_str(&alice_cred).unwrap()))
    .unwrap();

    // Perform 1 protected `memory_write`, leaving only `session_checkpoint` with remaining quota.
    let mcp_call = |tool: &str, arguments: Value| {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        });
        let addr = endpoint.http_addr;
        let tok = alice_token.clone();
        async move {
            let resp = send_loopback_http_once(LoopbackRequest {
                addr,
                method: "POST".parse().unwrap(),
                path: DEFAULT_MCP_PATH,
                token: &tok,
                mcp_protocol_version: Some("2025-11-25"),
                body: Some(body.to_string().into()),
                connect_timeout: Duration::from_secs(2),
                request_timeout: Duration::from_secs(5),
            })
            .await
            .unwrap();
            assert_eq!(resp.status, 200);
            let v: Value = serde_json::from_slice(&resp.body).unwrap();
            assert!(
                v["error"].is_null() && v["result"]["isError"] != true,
                "{v}"
            );
        }
    };
    mcp_call(
        "memory_write",
        json!({
            "project_id": proj_a,
            "idempotency_key": "e2-synthetic-write-1",
            "kind": "working",
            "content": {"title": "synthetic", "body": "overview charge check"}
        }),
    )
    .await;

    // 5. Real `workspace-config` deliveries: Codex write, role mismatch, lock busy, drift/link,
    //    remove residual binding, Antigravity two-file plugin, Antigravity out-of-repo export.
    let run_ws_cfg = |args: &[&str]| {
        let mut full = vec!["workspace-config"];
        full.extend(args);
        let out = cli_command(&data_dir, Some(&runtime_dir), None, &full)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "workspace-config {args:?} failed: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_ws_cfg(&[
        "apply",
        "--root",
        ws_a.to_str().unwrap(),
        "--project-id",
        &proj_a,
        "--workspace-id",
        &ws_a_id,
        "--client",
        "codex",
        "--role",
        "write",
        "--agent-credential",
        &alice_cred,
        "--confirm",
    ]);

    let (code, golden, human_golden) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 0, "{golden}");
    assert_eq!(golden["result"], "complete");
    assert_eq!(golden["server"]["facts"]["permit"]["state"], "active");
    assert_eq!(golden["server"]["facts"]["permit"]["writes_left"], 1);
    assert_eq!(
        golden["server"]["facts"]["permit"]["operations"],
        json!([
            {"op": "memory_write", "left": 0},
            {"op": "session_checkpoint", "left": 1}
        ])
    );
    assert_eq!(
        golden["local"],
        json!({"receipt": "matched", "client": "codex", "role": "write", "files": "matched"})
    );
    assert_eq!(
        golden["unobserved"],
        json!({
            "app_loaded": "unknown",
            "approval": "unknown",
            "bridge": "unknown",
            "credential_possession": "unknown"
        })
    );
    for forbidden in [
        sentinel_name,
        &alice_cred,
        alice_token.as_hex_str(),
        "测试 空间",
        "数据 目录",
        "127.0.0.1",
    ] {
        assert!(!golden.to_string().contains(forbidden));
        assert!(!human_golden.contains(forbidden));
    }

    // Consume final write (`session_checkpoint`) -> active zero-balance permit is still `complete` (exit 0)!
    mcp_call(
        "session_checkpoint",
        json!({
            "project_id": proj_a,
            "idempotency_key": "e2-synthetic-ckpt-1",
            "title": "synthetic checkpoint",
            "completed": ["step-1"],
            "remaining": [],
            "blockers": []
        }),
    )
    .await;
    let (code, zero_bal, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 0);
    assert_eq!(zero_bal["server"]["facts"]["permit"]["state"], "active");
    assert_eq!(zero_bal["server"]["facts"]["permit"]["writes_left"], 0);

    // Zero persistent mutation proof across repeated `--json` and human `overview --stdin` runs!
    let tree_before = (
        snapshot_non_db_tree(&data_dir),
        snapshot_non_db_tree(&runtime_dir),
        snapshot_non_db_tree(&ws_a),
    );
    let status_before = admin_id(
        &[
            "project-write-protection-status",
            &proj_a,
            "--principal-id",
            &alice,
        ],
        None,
    );
    thread::sleep(Duration::from_millis(25));
    for _ in 0..3 {
        let (c, _, _) = run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
        assert_eq!(c, 0);
    }
    let tree_after = (
        snapshot_non_db_tree(&data_dir),
        snapshot_non_db_tree(&runtime_dir),
        snapshot_non_db_tree(&ws_a),
    );
    let status_after = admin_id(
        &[
            "project-write-protection-status",
            &proj_a,
            "--principal-id",
            &alice,
        ],
        None,
    );
    assert_eq!(
        tree_after, tree_before,
        "overview mutated local files or object keys"
    );
    assert_eq!(
        status_after["last_accepted_ms"], status_before["last_accepted_ms"],
        "overview advanced persistent security_clock"
    );
    assert_eq!(status_after["permit"], status_before["permit"]);

    // Downgrade Alice's grant to `read` while Codex `write` receipt remains -> `role_mismatch` (exit 3)!
    admin_id(&["grant", &alice, &proj_a, "read"], None);
    let (code, mismatch_role, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 3);
    assert_eq!(mismatch_role["server"]["facts"]["grant"], "read");
    assert_eq!(mismatch_role["local"]["role"], "write");
    assert_eq!(mismatch_role["reasons"], json!(["role_mismatch"]));

    // Query Bob while Alice's receipt is active -> `receipt=other`, `receipt_unverified` (exit 3).
    let (code, other_rcpt, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &bob));
    assert_eq!(code, 3);
    assert_eq!(other_rcpt["local"]["receipt"], "other");
    assert_eq!(other_rcpt["local"]["client"], "unknown");
    assert_eq!(other_rcpt["reasons"], json!(["receipt_unverified"]));

    // Busy `workspace-config.lock` -> `receipt=unknown`, `receipt_unverified` (exit 3).
    {
        let held = mnemosyne_platform::fs_sec::open_existing_configuration_lock(&data_dir).unwrap();
        held.try_lock().unwrap();
        let (code, locked_rep, _) =
            run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &bob));
        assert_eq!(code, 3);
        assert_eq!(locked_rep["local"]["receipt"], "unknown");
        assert_eq!(locked_rep["reasons"], json!(["receipt_unverified"]));
    }

    // Remove Codex config -> residual role binding remains, `receipt=absent`, exit 0!
    run_ws_cfg(&[
        "remove",
        "--root",
        ws_a.to_str().unwrap(),
        "--project-id",
        &proj_a,
        "--workspace-id",
        &ws_a_id,
        "--client",
        "codex",
        "--role",
        "write",
        "--confirm",
    ]);
    let (code, after_remove, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &alice));
    assert_eq!(code, 0);
    assert_eq!(after_remove["local"]["receipt"], "absent");

    // Antigravity two-file in-workspace plugin (`bob` downgraded to `read` for `role=read` delivery).
    admin_id(&["grant", &bob, &proj_a, "read"], None);
    run_ws_cfg(&[
        "apply",
        "--root",
        ws_a.to_str().unwrap(),
        "--project-id",
        &proj_a,
        "--workspace-id",
        &ws_a_id,
        "--client",
        "antigravity",
        "--role",
        "read",
        "--agent-credential",
        &bob_cred,
        "--confirm",
    ]);
    let (code, ag_in_repo, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &bob));
    assert_eq!(code, 0, "{ag_in_repo}");
    assert_eq!(
        ag_in_repo["local"],
        json!({"receipt": "matched", "client": "antigravity", "role": "read", "files": "matched"})
    );

    run_ws_cfg(&[
        "remove",
        "--root",
        ws_a.to_str().unwrap(),
        "--project-id",
        &proj_a,
        "--workspace-id",
        &ws_a_id,
        "--client",
        "antigravity",
        "--role",
        "read",
        "--confirm",
    ]);

    // Antigravity out-of-repo export -> `receipt=matched, files=unknown`, `files_unverified` (exit 3).
    let exports_base = data_dir.join("workspace-config-exports");
    let export_slot = exports_base.join("mnem-r");
    ensure_private_dir(&exports_base).unwrap();
    ensure_private_dir(&export_slot).unwrap();
    run_ws_cfg(&[
        "export",
        "--root",
        ws_a.to_str().unwrap(),
        "--project-id",
        &proj_a,
        "--workspace-id",
        &ws_a_id,
        "--client",
        "antigravity",
        "--role",
        "read",
        "--export-dir",
        export_slot.to_str().unwrap(),
        "--agent-credential",
        &bob_cred,
        "--confirm",
    ]);
    let (code, ag_export, _) = run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &bob));
    assert_eq!(code, 3);
    assert_eq!(
        ag_export["local"],
        json!({"receipt": "matched", "client": "antigravity", "role": "read", "files": "unknown"})
    );
    assert_eq!(ag_export["reasons"], json!(["files_unverified"]));

    // 6. Environment override, wrong runtime_dir (must not create subdirs!), backend/instance mismatch,
    //    and post-stop `publication_unverified`.
    let q_bytes = serde_json::to_vec(&make_query(&proj_a, &ws_a_id, &ws_a, &bob)).unwrap();
    let (env_code, env_out, _) = run_overview_raw(
        Some((mnemosyne_platform::ENV_AUTH_TOKEN_VAR, &"a".repeat(64))),
        &["--json", "overview", "--stdin"],
        Some(&q_bytes),
    );
    assert_eq!(env_code, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&env_out).unwrap()["reasons"],
        json!(["environment_override"])
    );

    let empty_alt_runtime = base.join("空运行目录");
    ensure_private_dir(&empty_alt_runtime).unwrap();
    let mut wrong_r = make_query(&proj_a, &ws_a_id, &ws_a, &bob);
    wrong_r["runtime_dir"] = json!(empty_alt_runtime.to_str().unwrap());
    let (wr_code, wr_val, _) = run_overview_json_query(&wrong_r);
    assert_eq!(wr_code, 1);
    assert_eq!(wr_val["reasons"], json!(["publication_unverified"]));
    assert_eq!(fs::read_dir(&empty_alt_runtime).unwrap().count(), 0);

    let mut wrong_backend = make_query(&proj_a, &ws_a_id, &ws_a, &bob);
    wrong_backend["backend"] = json!("os_keyring");
    let (wb_code, wb_val, _) = run_overview_json_query(&wrong_backend);
    assert_eq!(wb_code, 1);
    assert_eq!(wb_val["reasons"], json!(["target_changed"]));

    let (stop_code, _) = run_cli_args(
        &data_dir,
        Some(&runtime_dir),
        None,
        &["stop", "--expect-instance", &instance_id],
    );
    assert_eq!(stop_code, 0);
    let _ = daemon.0.take().unwrap().wait();

    let (post_stop_code, post_stop_val, _) =
        run_overview_json_query(&make_query(&proj_a, &ws_a_id, &ws_a, &bob));
    assert_eq!(post_stop_code, 1);
    assert_eq!(post_stop_val["reasons"], json!(["publication_unverified"]));
}
