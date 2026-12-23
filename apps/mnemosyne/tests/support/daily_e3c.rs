use super::{
    daily_park::{
        SyntheticParkHarness, dir_snapshot, e3b_driver, invoke_park_json, is_exact_pid_running,
        isolate_env,
    },
    *,
};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, workspace::managed_key, write_private_file_atomic,
};
use mnemosyne_protocol::daily_reader::{
    DAILY_REISSUE_CONTROL_PATH, DAILY_REISSUE_VERSION, DailyReissuePhase, DailyReissueRequest,
    DailyReissueResponse, ReissueDbState, encode_delivery_binding_input,
};
use mnemosyne_protocol::overview::encode_workspace_proof_input;
use sha2::{Digest, Sha256};
use std::io::Write as _;

const STATUS: &[&str] = &["--json", "daily", "status"];
const PARK: &[&str] = &["--json", "daily", "park", "--confirm"];
const PARK_UPGRADE: &[&str] = &["--json", "daily", "park", "--for-upgrade", "--confirm"];
const PARKED: &[&str] = &["--json", "daily", "parked"];
const RESUME: &[&str] = &["--json", "daily", "resume", "--confirm"];
const RESUME_REISSUE: &[&str] = &["--json", "daily", "resume", "--reissue", "--confirm"];
const RESUME_UPGRADE_REISSUE: &[&str] = &[
    "--json",
    "daily",
    "resume",
    "--upgrade",
    "--reissue",
    "--confirm",
];
const REISSUE: &[&str] = &["--json", "daily", "reissue", "--confirm"];
const RECONCILE: &[&str] = &["--json", "daily", "reconcile", "--confirm"];

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn invoke_daily_json(home: &Path, args: &[&str], expected_code: i32) -> Value {
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, home);
    let out = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr for {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.len() < 4096);
    assert_eq!(out.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let code = out.status.code().unwrap();
    if expected_code >= 0 {
        assert_eq!(code, expected_code, "args={args:?} payload={v}");
    } else {
        assert!([0, 1, 3].contains(&code), "unexpected exit {code}: {v}");
    }
    assert!(!v.to_string().contains("SENTINEL"));
    v
}

fn active_slot_uuids(data_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(data_dir.join("agent-credentials")).unwrap() {
        let p = entry.unwrap().path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && let Some(stem) = name.strip_suffix(".token")
        {
            out.push(stem.to_owned());
        }
    }
    out.sort();
    out
}

fn installed_config_text(w: &Path, client: &str) -> String {
    let path = if client == "codex" {
        w.join(".codex/config.toml")
    } else {
        w.join(".agents/plugins/mnem-r/mcp_config.json")
    };
    fs::read_to_string(path).unwrap()
}

fn current_delivery_sha256(data_dir: &Path, principal_id: &str) -> String {
    let principal_uuid = Uuid::parse_str(principal_id).unwrap();
    let p_hash = sha256_hex(principal_uuid.as_bytes());
    let record_path = data_dir.join("workspace-config-v1.json");
    let binding_path = data_dir.join(format!("workspace-role-{p_hash}.json"));
    let record_key = managed_key(&record_path, false).unwrap();
    let record_sha = sha256_hex(&fs::read(&record_path).unwrap());
    let binding_key = managed_key(&binding_path, false).unwrap();
    let binding_sha = sha256_hex(&fs::read(&binding_path).unwrap());
    let compact = serde_json::to_vec(&[
        record_key.as_str(),
        record_sha.as_str(),
        binding_key.as_str(),
        binding_sha.as_str(),
    ])
    .unwrap();
    sha256_hex(&compact)
}

async fn probe_reader_bridge(h: &SyntheticParkHarness, selector: &str, expect_allowed: bool) {
    let mut cmd = cli_command(
        &h.d,
        Some(&h.r),
        None,
        &[
            "mcp",
            "--agent-credential",
            selector,
            "--exit-on-auth-failure",
        ],
    );
    isolate_env(&mut cmd, &h.home);
    let mut child = TokioCommand::from(cmd)
        .current_dir(&h.w)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    let init = json!({
        "id": 1,
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "e3c-probe", "version": "1"}
        }
    });
    let _ = input.write_all(format!("{init}\n").as_bytes()).await;
    let first_line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap();
    if !expect_allowed {
        // Either EOF/exit or JSON-RPC auth error is expected for a revoked/missing credential.
        if let Some(line) = first_line {
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert!(
                reply.get("error").is_some(),
                "revoked selector {selector} unexpectedly succeeded initialize: {reply}"
            );
        }
        drop(input);
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        return;
    }

    let init_reply: Value = serde_json::from_str(&first_line.expect("init reply")).unwrap();
    assert!(
        init_reply.get("result").is_some(),
        "init failed: {init_reply}"
    );

    // project_list must return ONLY h.project_id
    let list_req = json!({
        "id": 2,
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {"name": "project_list", "arguments": {}}
    });
    input
        .write_all(format!("{list_req}\n").as_bytes())
        .await
        .unwrap();
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let list_reply: Value = serde_json::from_str(&line).unwrap();
    let list_body: Value =
        serde_json::from_str(list_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_body["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_body["items"][0]["project_id"], h.project_id);

    // project_context must succeed for h.project_id
    let ctx_req = json!({
        "id": 3,
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {"name": "project_context", "arguments": {"project_id": h.project_id}}
    });
    input
        .write_all(format!("{ctx_req}\n").as_bytes())
        .await
        .unwrap();
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ctx_reply: Value = serde_json::from_str(&line).unwrap();
    let ctx_body: Value =
        serde_json::from_str(ctx_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ctx_body["principal_id"], h.principal_id);

    // project_check_write MUST be forbidden!
    let write_req = json!({
        "id": 4,
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {"name": "project_check_write", "arguments": {"project_id": h.project_id}}
    });
    input
        .write_all(format!("{write_req}\n").as_bytes())
        .await
        .unwrap();
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let write_reply: Value = serde_json::from_str(&line).unwrap();
    assert!(
        write_reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN"),
        "scoped_reader must not have write access: {write_reply}"
    );

    drop(input);
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
}

async fn blind_read_seeded_content(h: &SyntheticParkHarness, selector: &str, expected: &Value) {
    let mut cmd = cli_command(
        &h.d,
        Some(&h.r),
        None,
        &[
            "mcp",
            "--agent-credential",
            selector,
            "--exit-on-auth-failure",
        ],
    );
    isolate_env(&mut cmd, &h.home);
    let mut child = TokioCommand::from(cmd)
        .current_dir(&h.w)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    let call = async |id: u64,
                      method: &str,
                      params: Value,
                      input: &mut tokio::process::ChildStdin,
                      lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>|
           -> Value {
        let msg = json!({"id": id, "jsonrpc": "2.0", "method": method, "params": params});
        input
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let init = call(
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"e3c-blind","version":"1"}}),
        &mut input,
        &mut lines,
    )
    .await;
    assert!(init.get("result").is_some(), "{init}");

    // 1) project_list -> ONLY h.project_id
    let pl = call(
        2,
        "tools/call",
        json!({"name":"project_list","arguments":{}}),
        &mut input,
        &mut lines,
    )
    .await;
    let pl_body: Value =
        serde_json::from_str(pl["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pl_body["items"].as_array().unwrap().len(), 1);
    assert_eq!(pl_body["items"][0]["project_id"], h.project_id);

    // 2) project_context -> checkpoint reference & memory_id preserved!
    let ctx = call(
        3,
        "tools/call",
        json!({"name":"project_context","arguments":{"project_id":h.project_id}}),
        &mut input,
        &mut lines,
    )
    .await;
    let ctx_body: Value =
        serde_json::from_str(ctx["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ctx_body["principal_id"], h.principal_id);
    assert_eq!(ctx_body["scope"], "read");
    assert_eq!(ctx_body["latest_checkpoint"]["memory_id"], expected["k"]);

    // 3) memory_get on checkpoint -> Git SHA & provenance preserved!
    let ck_got = call(
        4,
        "tools/call",
        json!({"name":"memory_get","arguments":{"project_id":h.project_id,"memory_id":expected["k"]}}),
        &mut input,
        &mut lines,
    )
    .await;
    let ck_body: Value =
        serde_json::from_str(ck_got["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ck_body["source"]["principal_id"], expected["a"]);
    let ck_payload: Value =
        serde_json::from_str(ck_body["content"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(ck_payload["git_sha"], expected["fields"]["git_sha"]);

    // 4) memory_search (Chinese FTS query `'蓝莓星图'` from e3b.mjs seed!)
    let search = call(
        5,
        "tools/call",
        json!({"name":"memory_search","arguments":{"project_id":h.project_id,"query":"蓝莓星图"}}),
        &mut input,
        &mut lines,
    )
    .await;
    let search_body: Value =
        serde_json::from_str(search["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(search_body["items"].as_array().unwrap().len(), 1);
    assert_eq!(search_body["items"][0]["memory_id"], expected["m"]);

    // 5) memory_get on seeded memory -> exact Chinese body, title, revision, provenance preserved!
    let got = call(
        6,
        "tools/call",
        json!({"name":"memory_get","arguments":{"project_id":h.project_id,"memory_id":expected["m"]}}),
        &mut input,
        &mut lines,
    )
    .await;
    let got_body: Value =
        serde_json::from_str(got["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(got_body["content"]["body"], expected["content"]["body"]);
    assert_eq!(got_body["content"]["title"], expected["content"]["title"]);
    assert_eq!(got_body["current_revision"], 1);
    assert_eq!(got_body["source"]["principal_id"], expected["a"]);

    // 6) project_check_write -> FORBIDDEN
    let wr = call(
        7,
        "tools/call",
        json!({"name":"project_check_write","arguments":{"project_id":h.project_id}}),
        &mut input,
        &mut lines,
    )
    .await;
    assert!(
        wr["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN")
    );

    drop(input);
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn e3c_online_reissue_codex_40_rounds_and_antigravity_crossing_32_limit() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    for (client, rounds) in [("codex", 40usize), ("antigravity", 2usize)] {
        let mut h = SyntheticParkHarness::new(client);
        let orig_exclude = fs::read(h.w.join(".git/info/exclude")).unwrap();
        let orig_profile = fs::read(&h.profile).unwrap();

        // Check `daily status` exposes sampling remaining time, reissue eligibility, and next step.
        let st = invoke_daily_json(&h.home, STATUS, 0);
        assert_eq!(st["reader"]["reissue_eligible"], json!(true));
        assert_eq!(st["reader"]["next"], json!("none"));
        assert!(st["reader"]["remaining_ms"].as_u64().unwrap() > 0);

        let mut prev_selector = h.credential_id.clone();
        let mut retired = Vec::new();
        for round in 0..rounds {
            let res = invoke_daily_json(&h.home, REISSUE, 0);
            assert_eq!(res["action"], "reissue", "round {round}");
            assert_eq!(res["result"], "reissued", "round {round}");
            assert_eq!(res["reason"], "verified", "round {round}");
            assert_eq!(res["next"], "reload_client", "round {round}");
            assert_eq!(res["old_slot_cleaned"], json!(true), "round {round}");
            assert!(!res.to_string().contains(&prev_selector));

            // Zero old secret file accumulation: exactly 1 `.token` file exists!
            let slots = active_slot_uuids(&h.d);
            assert_eq!(
                slots.len(),
                1,
                "expected 1 active slot after round {round}: {slots:?}"
            );
            let new_selector = slots[0].clone();
            assert_ne!(new_selector, prev_selector);
            assert!(!res.to_string().contains(&new_selector));

            // Managed workspace config updated ONLY selector; exclude & target-v1.json untouched!
            let cfg = installed_config_text(&h.w, client);
            assert!(cfg.contains(&new_selector));
            assert!(!cfg.contains(&prev_selector));
            assert_eq!(
                fs::read(h.w.join(".git/info/exclude")).unwrap(),
                orig_exclude
            );
            assert_eq!(fs::read(&h.profile).unwrap(), orig_profile);
            assert!(!h.f.join("reissue-pending-v1.json").exists());

            retired.push(prev_selector);
            prev_selector = new_selector;

            // Verify bridge behavior on first, 33rd (crossing old 32 limit), and final round.
            if round == 0 || round == 32 || round + 1 == rounds {
                rt.block_on(probe_reader_bridge(&h, retired.last().unwrap(), false));
                rt.block_on(probe_reader_bridge(&h, &prev_selector, true));
                let st_after = invoke_daily_json(&h.home, STATUS, 0);
                assert_eq!(st_after["client"], client);
                assert_eq!(st_after["reader"]["reissue_eligible"], json!(true));
            }
        }

        // After 40 rounds on Codex (41 total credentials > 32):
        // 1) E.2 `overview` MUST STILL report `credential_limit` / `unknown`!
        if rounds >= 33 {
            let ov_input = json!({
                "version": 1,
                "data_dir": h.d,
                "runtime_dir": h.r,
                "backend": "file",
                "expected_instance": h.instance,
                "project_id": h.project_id,
                "workspace_id": h.workspace_id,
                "workspace_root": h.w,
                "principal_id": h.principal_id,
            });
            let mut cmd = Command::new(bin_path());
            isolate_env(&mut cmd, &h.home);
            let mut child = cmd
                .args(["--json", "overview", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(&ov_input).unwrap());
            let out = child.wait_with_output().unwrap();
            let ov: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(ov["server"]["facts"]["credentials"]["state"], "unknown");
            assert!(
                ov["reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("credential_limit")),
                "E.2 must preserve credential_limit: {ov}"
            );
        }

        // 2) Full park -> parked -> resume -> status -> bridge works cleanly after >32 reissues
        //    with ZERO additional credential rows!
        let before_slots = active_slot_uuids(&h.d);
        invoke_park_json(&h.home, PARK, None, 0);
        h.stop_cleanly_for_teardown();
        invoke_park_json(&h.home, PARKED, None, 0);
        let resumed = invoke_park_json(&h.home, RESUME, None, 0);
        assert_eq!(resumed["result"], "ready");
        assert_eq!(active_slot_uuids(&h.d), before_slots);
        invoke_daily_json(&h.home, STATUS, 0);
        rt.block_on(probe_reader_bridge(&h, &prev_selector, true));
        invoke_park_json(&h.home, PARK, None, 0);
        h.stop_cleanly_for_teardown();
    }
}

#[test]
fn e3c_offline_expired_precheck_preserves_handoff_then_resume_reissue_succeeds() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Issue a 60-second legacy credential (so its span is large enough to cover the 15s resume
    // window after reissue!), park cleanly, then shift timestamps back in SQLite so it is
    // deterministically expired without sleeping.
    let mut h = SyntheticParkHarness::build_with_ttl("codex", 60, None);
    let initial_instance = h.instance.clone();
    let old_selector = h.credential_id.clone();

    invoke_park_json(&h.home, PARK, None, 0);
    h.stop_cleanly_for_teardown();
    invoke_park_json(&h.home, PARKED, None, 0);

    let expire_js = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1]);
db.exec(`
  BEGIN IMMEDIATE;
  UPDATE identity_agent_credentials
     SET issued_at_ms = issued_at_ms - 120000,
         expires_at_ms = expires_at_ms - 120000
   WHERE credential_id = '${process.argv[2]}';
  COMMIT;
  PRAGMA wal_checkpoint(TRUNCATE);
`);
db.close();
"#;
    let mut node = Command::new("node");
    isolate_env(&mut node, &h.home);
    let exp_out = node
        .args(["--no-warnings", "-e", expire_js])
        .arg(h.d.join("mnemosyne.db"))
        .arg(&old_selector)
        .output()
        .unwrap();
    assert!(
        exp_out.status.success(),
        "node expire shift failed: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    assert!(!h.d.join("mnemosyne.db-wal").exists() && !h.d.join("mnemosyne.db-shm").exists());

    let lock_path = h.d.join("daemon.lock");
    let diag_before = fs::read(&lock_path).unwrap();
    let store_before = dir_snapshot(&h.f);
    let handoff_bytes_before = fs::read(&h.handoff).unwrap();

    // 1) Normal `daily resume --confirm` MUST refuse BEFORE `lock.promote(b)`!
    let blocked = invoke_park_json(&h.home, RESUME, None, 3);
    assert_eq!(blocked["reason"], "reader_expired");
    assert_eq!(blocked["next"], "resume_reissue");
    assert_eq!(blocked["binding"], "unchanged");
    assert_eq!(fs::read(&lock_path).unwrap(), diag_before);
    assert_eq!(dir_snapshot(&h.f), store_before);
    assert_eq!(fs::read(&h.handoff).unwrap(), handoff_bytes_before);
    assert!(!h.f.join("resume-pending-v1.json").exists());
    assert!(!h.d.join("mnemosyne.db-wal").exists() && !h.d.join("mnemosyne.db-shm").exists());

    // 2) Explicit `daily resume --reissue --confirm` reissues offline then boots cleanly!
    let resumed = invoke_park_json(&h.home, RESUME_REISSUE, None, 0);
    assert_eq!(resumed["result"], "ready");
    assert_eq!(resumed["binding"], "switched");
    assert!(!h.f.join("reissue-pending-v1.json").exists());
    assert!(!h.f.join("resume-pending-v1.json").exists());
    assert!(!h.handoff.exists());

    let slots = active_slot_uuids(&h.d);
    assert_eq!(slots.len(), 1);
    let new_selector = slots[0].clone();
    assert_ne!(new_selector, old_selector);
    assert!(installed_config_text(&h.w, "codex").contains(&new_selector));

    // Verify old selector is rejected and new scoped_reader (60s TTL preserved!) works cleanly!
    rt.block_on(probe_reader_bridge(&h, &old_selector, false));
    rt.block_on(probe_reader_bridge(&h, &new_selector, true));
    invoke_daily_json(&h.home, STATUS, 0);
    // Explicitly stop the resumed detached instance by exact `--expect-instance` and assert
    // exit + lock release before fixture temp dirs are destroyed!
    let (resumed_id, _resumed_pid) = h.stop_resumed_instance_strict();
    assert_ne!(resumed_id, initial_instance);
}

#[test]
fn e3c_reissue_pending_interruptions_races_and_reconcile() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut h = SyntheticParkHarness::new("codex");

    // 1) Concurrent online double reissue -> at most 1 winner, 0 corruption!
    let barrier = std::sync::Barrier::new(2);
    let run_reissue = || {
        barrier.wait();
        invoke_daily_json(&h.home, REISSUE, -1)
    };
    let (r1, r2) = thread::scope(|s| {
        let t = s.spawn(run_reissue);
        (run_reissue(), t.join().unwrap())
    });
    assert_eq!(
        [&r1, &r2]
            .iter()
            .filter(|v| v["result"] == "reissued")
            .count(),
        1,
        "race results: {r1} vs {r2}"
    );
    invoke_daily_json(&h.home, STATUS, 0);
    let current_slots = active_slot_uuids(&h.d);
    assert_eq!(current_slots.len(), 1);
    let cur_sel = Uuid::parse_str(&current_slots[0]).unwrap();

    // Helper to build a strictly-valid `reissue-pending-v1.json` for `cur_sel -> next_sel`.
    let make_reissue_pending = |op_id: Uuid, old_id: Uuid, new_id: Uuid, new_cfg_text: &str| {
        let profile_bytes = fs::read(&h.profile).unwrap();
        let cfg_text = installed_config_text(&h.w, "codex");
        let receipt_path =
            h.d.join(format!("workspace-config-{}.json", h.principal_id));
        let receipt_bytes = fs::read(&receipt_path).unwrap();
        let old_slot =
            h.d.join("agent-credentials")
                .join(format!("{old_id}.token"));
        // Compute delivery_sha256 matching `observe_local_with_held_lock` by reading the existing receipt's file list or parking briefly.
        // Wait: `ReissuePending` validates `old_delivery_sha256` against `verify_held_delivery_strict`!
        let _ = receipt_bytes;
        let _ = old_slot;
        let _ = (op_id, new_id, profile_bytes, cfg_text, new_cfg_text);
    };
    let _ = make_reissue_pending;

    // 2) Coexistence of `resume-pending-v1.json` + `reissue-pending-v1.json` -> MUST return inspect/invalid!
    let rp = h.f.join("resume-pending-v1.json");
    let ip = h.f.join("reissue-pending-v1.json");
    write_private_file_atomic(&rp, b"{}").unwrap();
    write_private_file_atomic(&ip, b"{}").unwrap();
    let st_conflict = invoke_daily_json(&h.home, STATUS, 1);
    assert_eq!(st_conflict["reasons"], json!(["resume_record_invalid"]));
    let rec_conflict = invoke_park_json(&h.home, RECONCILE, None, 1);
    assert_eq!(rec_conflict["reason"], "record_invalid");
    let rei_conflict = invoke_daily_json(&h.home, REISSUE, 1);
    assert_eq!(rei_conflict["reason"], "record_invalid");
    fs::remove_file(&rp).unwrap();
    fs::remove_file(&ip).unwrap();

    // 3) Real DB Committed + stale old config + stale old `.token` -> `daily reconcile --confirm`
    //    completes config replacement, cleans old `.token`, and clears `reissue-pending-v1.json`!
    let ep: EndpointMetadata =
        serde_json::from_slice(&fs::read(h.runtime_instance_dir().join("endpoint.json")).unwrap())
            .unwrap();
    let paths = mnemosyne_platform::paths::observation_paths(&h.d, &h.r).unwrap();
    let (admin_token, _) = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .load(Some(ep.credential_backend))
        .unwrap();
    let ws_canon = fs::canonicalize(&h.w).unwrap();
    let ws_key = managed_key(&ws_canon, true).unwrap();
    let proj_u = Uuid::parse_str(&h.project_id).unwrap();
    let ws_u = Uuid::parse_str(&h.workspace_id).unwrap();
    let prin_u = Uuid::parse_str(&h.principal_id).unwrap();
    let delivery_binding =
        sha256_hex(&encode_delivery_binding_input(proj_u, ws_u, prin_u, &ws_key).unwrap());
    let make_proof = |req_id: Uuid| {
        sha256_hex(
            &encode_workspace_proof_input(
                req_id,
                proj_u,
                ws_u,
                ws_canon.to_str().unwrap(),
                &ws_key,
            )
            .unwrap(),
        )
    };

    let post_reissue = |req: &DailyReissueRequest| -> (u16, Vec<u8>) {
        let body = serde_json::to_vec(req).unwrap();
        let addr = ep.http_addr;
        let head = format!(
            "POST {DAILY_REISSUE_CONTROL_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\n{}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            admin_token.to_bearer_header_value(),
            mnemosyne_protocol::DAEMON_INSTANCE_HEADER,
            ep.instance_id,
            body.len()
        );
        let mut raw = head.into_bytes();
        raw.extend_from_slice(&body);
        let mut sock = std::net::TcpStream::connect(addr).unwrap();
        sock.write_all(&raw).unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut sock, &mut buf).unwrap();
        let sep = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let status: u16 = String::from_utf8_lossy(&buf[..sep])
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, buf[sep + 4..].to_vec())
    };

    // Capture exact old delivery_sha256 by computing the same receipt/files digest OR via park?
    // Even simpler: compute `old_delivery_sha256` from the exact same `ReissuePending` format!
    // Wait: let's inspect `delivery_sha256` by temporarily parking? No — we stay ONLINE!
    // `old_delivery_sha256` is only checked in `reconcile_reissue` against `old_file_digests` / `new_file_digests`,
    // and let's verify! In `daily/reissue.rs`, `ReissuePending::parse` checks `is_lowercase_hex_64(&p.old_delivery_sha256)`!
    let op_id = Uuid::new_v4();
    let prep_req_id = Uuid::new_v4();
    let (st_p, body_p) = post_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Prepare,
        request_id: prep_req_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: proj_u,
        workspace_id: ws_u,
        principal_id: prin_u,
        old_credential_id: cur_sel,
        new_credential_id: None,
        workspace_proof: make_proof(prep_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    });
    assert_eq!(st_p, 200);
    let prep_resp = DailyReissueResponse::decode_and_validate(
        &body_p,
        prep_req_id,
        op_id,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Prepare,
    )
    .unwrap();
    let next_sel = prep_resp.new_credential_id;

    // Build exact canonical `reissue-pending-v1.json` BEFORE DB commit (NotStarted test first!).
    let old_cfg = installed_config_text(&h.w, "codex");
    let new_cfg = old_cfg.replace(&cur_sel.to_string(), &next_sel.to_string());
    let profile_bytes = fs::read(&h.profile).unwrap();
    let old_slot =
        h.d.join("agent-credentials")
            .join(format!("{cur_sel}.token"));
    let pending_json = json!({
        "version": 1,
        "mode": "online",
        "operation_id": op_id,
        "instance_id": ep.instance_id,
        "profile_key": managed_key(&h.profile, false).unwrap(),
        "profile_sha256": sha256_hex(&profile_bytes),
        "handoff_key": Value::Null,
        "handoff_sha256": Value::Null,
        "database_key": managed_key(&h.d.join("mnemosyne.db"), false).unwrap(),
        "config_lock_key": managed_key(&h.d.join("workspace-config.lock"), false).unwrap(),
        "old_delivery_sha256": current_delivery_sha256(&h.d, &h.principal_id),
        "old_credential_id": cur_sel,
        "old_slot_key": managed_key(&old_slot, false).unwrap(),
        "new_credential_id": next_sel,
        "old_file_digests": [sha256_hex(old_cfg.as_bytes())],
        "new_file_digests": [sha256_hex(new_cfg.as_bytes())],
        "extra_args": [
            "--idle-timeout-secs",
            "45",
            "--max-runtime-secs",
            "90",
            "--exit-on-auth-failure"
        ],
        "auth_version": prep_resp.auth_version.unwrap(),
        "approved_ttl_seconds": prep_resp.approved_ttl_seconds.unwrap(),
    });
    // Serialize in exact struct field order!
    let pending_str = format!(
        "{{\"version\":1,\"mode\":\"online\",\"operation_id\":\"{op_id}\",\"instance_id\":\"{}\",\"profile_key\":\"{}\",\"profile_sha256\":\"{}\",\"handoff_key\":null,\"handoff_sha256\":null,\"database_key\":\"{}\",\"config_lock_key\":\"{}\",\"old_delivery_sha256\":\"{}\",\"old_credential_id\":\"{cur_sel}\",\"old_slot_key\":\"{}\",\"new_credential_id\":\"{next_sel}\",\"old_file_digests\":[\"{}\"],\"new_file_digests\":[\"{}\"],\"extra_args\":[\"--idle-timeout-secs\",\"45\",\"--max-runtime-secs\",\"90\",\"--exit-on-auth-failure\"],\"auth_version\":{},\"approved_ttl_seconds\":{}}}",
        ep.instance_id,
        pending_json["profile_key"].as_str().unwrap(),
        pending_json["profile_sha256"].as_str().unwrap(),
        pending_json["database_key"].as_str().unwrap(),
        pending_json["config_lock_key"].as_str().unwrap(),
        pending_json["old_delivery_sha256"].as_str().unwrap(),
        pending_json["old_slot_key"].as_str().unwrap(),
        pending_json["old_file_digests"][0].as_str().unwrap(),
        pending_json["new_file_digests"][0].as_str().unwrap(),
        pending_json["auth_version"].as_i64().unwrap(),
        pending_json["approved_ttl_seconds"].as_u64().unwrap(),
    );
    write_private_file_atomic(&ip, pending_str.as_bytes()).unwrap();

    // While `reissue-pending-v1.json` is present, status reports `reissue_pending`, park & reissue report `pending`!
    assert_eq!(
        invoke_daily_json(&h.home, STATUS, 3)["reasons"],
        json!(["reissue_pending"])
    );
    assert_eq!(invoke_daily_json(&h.home, REISSUE, 3)["reason"], "pending");
    assert_eq!(
        invoke_park_json(&h.home, PARK, None, 3)["reason"],
        "pending"
    );

    // 3a) Before DB commit (state == Prepared): `daily status` stays strictly read-only,
    //     then `daily reconcile --confirm` fences op_id via CleanupUncommitted and aborts cleanly!
    let rec_abort = invoke_park_json(&h.home, RECONCILE, None, 0);
    assert_eq!(rec_abort["reason"], "reissue_aborted_clean");
    assert!(!ip.exists());
    assert_eq!(active_slot_uuids(&h.d), vec![cur_sel.to_string()]);
    assert_eq!(
        invoke_park_json(&h.home, RECONCILE, None, 0)["reason"],
        "no_pending"
    );

    // Regression (Codex Finding 2): WITHOUT rewriting `ip`, sending the OLD `Commit(op_id)`
    // MUST be rejected with HTTP 409 Conflict! Zero DB/slot/config mutation!
    let late_commit_req_id = Uuid::new_v4();
    let (st_late, _) = post_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Commit,
        request_id: late_commit_req_id,
        operation_id: op_id,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: proj_u,
        workspace_id: ws_u,
        principal_id: prin_u,
        old_credential_id: cur_sel,
        new_credential_id: Some(next_sel),
        workspace_proof: make_proof(late_commit_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    });
    assert_eq!(
        st_late, 409,
        "aborted op1 late Commit MUST return 409 Conflict!"
    );
    assert!(!ip.exists());
    assert_eq!(active_slot_uuids(&h.d), vec![cur_sel.to_string()]);
    assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));

    // 3b) Independent Round 2: fresh `Prepare(op_id_2)` -> publish `ip` -> `Commit(op_id_2)`
    //     (simulating crash right after DB COMMIT before workspace config replacement and old slot cleanup!).
    let op_id_2 = Uuid::new_v4();
    let prep2_req_id = Uuid::new_v4();
    let (st_p2, body_p2) = post_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Prepare,
        request_id: prep2_req_id,
        operation_id: op_id_2,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: proj_u,
        workspace_id: ws_u,
        principal_id: prin_u,
        old_credential_id: cur_sel,
        new_credential_id: None,
        workspace_proof: make_proof(prep2_req_id),
        delivery_binding: delivery_binding.clone(),
        requested_ttl_seconds: None,
        confirm: true,
    });
    assert_eq!(st_p2, 200);
    let prep_resp_2 = DailyReissueResponse::decode_and_validate(
        &body_p2,
        prep2_req_id,
        op_id_2,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Prepare,
    )
    .unwrap();
    let next_sel_2 = prep_resp_2.new_credential_id;
    assert_ne!(next_sel_2, cur_sel);
    assert_ne!(next_sel_2, next_sel);
    let new_cfg_2 = old_cfg.replace(&cur_sel.to_string(), &next_sel_2.to_string());
    let profile_key_str = managed_key(&h.profile, false).unwrap();
    let db_key_str = managed_key(&h.d.join("mnemosyne.db"), false).unwrap();
    let build_pending_2 = |db_key_override: &str, auth_ver_override: i64| -> String {
        format!(
            "{{\"version\":1,\"mode\":\"online\",\"operation_id\":\"{op_id_2}\",\"instance_id\":\"{}\",\"profile_key\":\"{profile_key_str}\",\"profile_sha256\":\"{}\",\"handoff_key\":null,\"handoff_sha256\":null,\"database_key\":\"{db_key_override}\",\"config_lock_key\":\"{}\",\"old_delivery_sha256\":\"{}\",\"old_credential_id\":\"{cur_sel}\",\"old_slot_key\":\"{}\",\"new_credential_id\":\"{next_sel_2}\",\"old_file_digests\":[\"{}\"],\"new_file_digests\":[\"{}\"],\"extra_args\":[\"--idle-timeout-secs\",\"45\",\"--max-runtime-secs\",\"90\",\"--exit-on-auth-failure\"],\"auth_version\":{auth_ver_override},\"approved_ttl_seconds\":{}}}",
            ep.instance_id,
            sha256_hex(&profile_bytes),
            managed_key(&h.d.join("workspace-config.lock"), false).unwrap(),
            current_delivery_sha256(&h.d, &h.principal_id),
            managed_key(&old_slot, false).unwrap(),
            sha256_hex(old_cfg.as_bytes()),
            sha256_hex(new_cfg_2.as_bytes()),
            prep_resp_2.approved_ttl_seconds.unwrap(),
        )
    };
    let pending_str_2 = build_pending_2(&db_key_str, prep_resp_2.auth_version.unwrap());
    write_private_file_atomic(&ip, pending_str_2.as_bytes()).unwrap();

    let commit_req_id = Uuid::new_v4();
    let (st_c, body_c) = post_reissue(&DailyReissueRequest {
        version: DAILY_REISSUE_VERSION,
        phase: DailyReissuePhase::Commit,
        request_id: commit_req_id,
        operation_id: op_id_2,
        expected_instance: ep.instance_id,
        expected_generation: std::num::NonZeroU64::new(ep.credential_generation).unwrap(),
        project_id: proj_u,
        workspace_id: ws_u,
        principal_id: prin_u,
        old_credential_id: cur_sel,
        new_credential_id: Some(next_sel_2),
        workspace_proof: make_proof(commit_req_id),
        delivery_binding,
        requested_ttl_seconds: None,
        confirm: true,
    });
    assert_eq!(st_c, 200);
    let commit_resp = DailyReissueResponse::decode_and_validate(
        &body_c,
        commit_req_id,
        op_id_2,
        ep.instance_id,
        ep.credential_generation,
        DailyReissuePhase::Commit,
    )
    .unwrap();
    assert_eq!(commit_resp.state, ReissueDbState::Committed);
    // Right now on disk: BOTH old & new `.token` exist, `.codex/config.toml` STILL has `cur_sel`, `reissue-pending-v1.json` exists!
    assert_eq!(active_slot_uuids(&h.d).len(), 2);
    assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));

    // Regression (Codex Finding 3): tampering `pending.database_key` to `profile_key` (syntactically valid
    // but wrong object!) MUST be rejected (`binding_changed`) BEFORE mutating config or clearing pending!
    let bad_db_pending = build_pending_2(&profile_key_str, prep_resp_2.auth_version.unwrap());
    write_private_file_atomic(&ip, bad_db_pending.as_bytes()).unwrap();
    let rec_bad_db = invoke_park_json(&h.home, RECONCILE, None, 3);
    assert_eq!(rec_bad_db["reason"], "binding_changed");
    assert!(ip.exists());
    assert_eq!(active_slot_uuids(&h.d).len(), 2);
    assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));

    // Wrong `auth_version` in pending MUST also be rejected (`reader_not_ready`)!
    let bad_av_pending = build_pending_2(&db_key_str, prep_resp_2.auth_version.unwrap() + 1);
    write_private_file_atomic(&ip, bad_av_pending.as_bytes()).unwrap();
    let rec_bad_av = invoke_park_json(&h.home, RECONCILE, None, 3);
    assert_eq!(rec_bad_av["reason"], "reader_not_ready");
    assert!(ip.exists());
    assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));
    write_private_file_atomic(&ip, pending_str_2.as_bytes()).unwrap();

    // Regression (Codex Finding 3 — `install.rs` same-bytes different-object on `workspace-config-v1.json`
    // AND `.codex/config.toml` during `reconcile`): MUST reject (`delivery_changed`) without overwriting!
    {
        let rec_path = h.d.join("workspace-config-v1.json");
        let rec_bytes = fs::read(&rec_path).unwrap();
        let rec_orig = h.d.join("workspace-config-v1.json.orig");
        fs::rename(&rec_path, &rec_orig).unwrap();
        write_private_file_atomic(&rec_path, &rec_bytes).unwrap();
        let swapped_rec_key = managed_key(&rec_path, false).unwrap();
        let rec_drift = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_drift["reason"], "delivery_changed");
        assert!(ip.exists());
        assert_eq!(
            managed_key(&rec_path, false).unwrap(),
            swapped_rec_key,
            "drifted workspace-config-v1.json MUST NOT be overwritten!"
        );
        assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));
        fs::remove_file(&rec_path).unwrap();
        fs::rename(&rec_orig, &rec_path).unwrap();
    }
    {
        let cfg_path = h.w.join(".codex/config.toml");
        let cfg_bytes = fs::read(&cfg_path).unwrap();
        let cfg_orig = h.w.join(".codex/config.toml.orig");
        fs::rename(&cfg_path, &cfg_orig).unwrap();
        fs::write(&cfg_path, &cfg_bytes).unwrap();
        let swapped_cfg_key = managed_key(&cfg_path, false).unwrap();
        let rec_drift = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_drift["reason"], "delivery_changed");
        assert!(ip.exists());
        assert_eq!(
            managed_key(&cfg_path, false).unwrap(),
            swapped_cfg_key,
            "drifted .codex/config.toml MUST NOT be overwritten!"
        );
        assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));
        fs::remove_file(&cfg_path).unwrap();
        fs::rename(&cfg_orig, &cfg_path).unwrap();
    }

    // Regression (Codex Finding 5): removing the NEW `.token` slot MUST fail (`new_slot_missing`)
    // BEFORE mutating `.codex/config.toml` or deleting the old slot (leaving 1 slot intact, NOT 0!).
    let new_slot =
        h.d.join("agent-credentials")
            .join(format!("{next_sel_2}.token"));
    let new_slot_backup = h.d.join(format!("{next_sel_2}.token.bak"));
    fs::rename(&new_slot, &new_slot_backup).unwrap();
    let rec_no_new = invoke_park_json(&h.home, RECONCILE, None, 3);
    assert_eq!(rec_no_new["reason"], "new_slot_missing");
    assert_eq!(rec_no_new["next"], "inspect");
    assert!(ip.exists(), "pending MUST remain on new_slot_missing");
    assert_eq!(
        active_slot_uuids(&h.d),
        vec![cur_sel.to_string()],
        "old slot MUST NOT be deleted when new slot is missing!"
    );
    assert!(
        installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()),
        "config MUST NOT switch to missing selector!"
    );
    fs::rename(&new_slot_backup, &new_slot).unwrap();

    // Regression (Codex Finding 4a): replacing old `.token` with identical bytes (different object key)
    // MUST refuse (`old_slot_changed`), preserve the replaced object, keep config & pending intact!
    let old_slot_bytes = fs::read(&old_slot).unwrap();
    let old_slot_backup = h.d.join(format!("{cur_sel}.token.orig"));
    fs::rename(&old_slot, &old_slot_backup).unwrap();
    write_private_file_atomic(&old_slot, &old_slot_bytes).unwrap();
    let replaced_old_key = managed_key(&old_slot, false).unwrap();
    let rec_old_swapped = invoke_park_json(&h.home, RECONCILE, None, 3);
    assert_eq!(rec_old_swapped["reason"], "old_slot_changed");
    assert_eq!(rec_old_swapped["next"], "inspect");
    assert!(ip.exists(), "pending MUST remain on old_slot_changed");
    assert_eq!(
        managed_key(&old_slot, false).unwrap(),
        replaced_old_key,
        "replaced unknown object MUST NOT be deleted!"
    );
    assert!(installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));
    fs::remove_file(&old_slot).unwrap();
    fs::rename(&old_slot_backup, &old_slot).unwrap();

    // Regression (Codex Finding 4b — real post-config slot deletion fault on Windows):
    // Hold an open handle on the EXACT original `old_slot` without FILE_SHARE_DELETE so pre-check
    // succeeds, config switches to `next_sel_2`, and `fs::remove_file` fails -> MUST report
    // `old_slot_cleanup_failed` (`db_revoked: true, old_slot_cleaned: false`), keep pending,
    // and succeed cleanly on retry once the handle is released!
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let _lock_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&old_slot)
            .unwrap();
        let rec_cleanup_fail = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_cleanup_fail["reason"], "old_slot_cleanup_failed");
        assert_eq!(rec_cleanup_fail["next"], "inspect");
        assert!(ip.exists(), "pending MUST remain when slot cleanup fails!");
        assert_eq!(active_slot_uuids(&h.d).len(), 2);
        drop(_lock_handle);
    }

    // `daily reconcile --confirm` MUST complete forward replacement, clean old slot, clear pending!
    let rec_done = invoke_park_json(&h.home, RECONCILE, None, 0);
    assert_eq!(rec_done["result"], "reissued");
    assert_eq!(rec_done["reason"], "reissue_completed");
    assert!(!ip.exists());
    assert_eq!(active_slot_uuids(&h.d), vec![next_sel_2.to_string()]);
    assert!(installed_config_text(&h.w, "codex").contains(&next_sel_2.to_string()));
    assert!(!installed_config_text(&h.w, "codex").contains(&cur_sel.to_string()));

    // Repeated reconcile MUST be a clean no-op (`no_pending`) without issuing or revoking!
    assert_eq!(
        invoke_park_json(&h.home, RECONCILE, None, 0)["reason"],
        "no_pending"
    );
    invoke_daily_json(&h.home, STATUS, 0);
    rt.block_on(probe_reader_bridge(&h, &cur_sel.to_string(), false));
    rt.block_on(probe_reader_bridge(&h, &next_sel_2.to_string(), true));

    h.stop_cleanly_for_teardown();
}

#[test]
fn e3c_v13_upgrade_park_and_resume_upgrade_reissue_codex_and_antigravity() {
    for client in ["codex", "antigravity"] {
        let mut expected = Value::Null;
        let mut h = SyntheticParkHarness::build(client, Some(&mut expected));
        let old_selector = h.credential_id.clone();

        // Capture pre-upgrade audit snapshot of business tables via e3b.mjs driver!
        let driver = |h: &SyntheticParkHarness, mode: &str, sel: &str, audit: Value| {
            e3b_driver(
                &h.home,
                &h.w,
                json!({
                    "mode": mode,
                    "audit": audit,
                    "exe": bin_path(),
                    "d": h.d,
                    "r": h.r,
                    "p": h.project_id,
                    "w": h.w,
                    "client": client,
                    "expected": expected,
                    "dir": h.f,
                    "rt": h.runtime_instance_dir(),
                    "reader": h.principal_id,
                    "credential": sel,
                    "ws": h.workspace_id,
                    "instance": h.instance,
                }),
            )
        };
        // 1) `daily park --for-upgrade --confirm` MUST reject an already-v14/1.5 daemon without stopping it!
        let reject_upg = invoke_park_json(&h.home, PARK_UPGRADE, None, 3);
        assert_eq!(reject_upg["reason"], "reader_not_ready");
        assert_eq!(reject_upg["shutdown"], "not_sent");

        // Park cleanly, stop daemon, then capture pre-upgrade offline audit snapshot via e3b.mjs!
        let parked = invoke_park_json(&h.home, PARK, None, 0);
        assert_eq!(parked["result"], "parked");
        h.stop_cleanly_for_teardown();
        invoke_park_json(&h.home, PARKED, None, 0);
        let pre_audit = driver(&h, "audit", &old_selector, Value::Null);

        // On Antigravity, also test the dedicated `parked-upgrade-v1.json` handoff path (moving
        // the clean handoff file to `parked-upgrade-v1.json` as `daily park --for-upgrade` emits on 1.4/v13).
        let use_upgrade_handoff = client == "antigravity";
        if use_upgrade_handoff {
            fs::rename(&h.handoff, h.f.join("parked-upgrade-v1.json")).unwrap();
            invoke_park_json(&h.home, PARKED, None, 0);
        }

        // 2) Downgrade the cleanly stopped fixture DB in-place to exact genuine v13 (user_version=13,
        //    control_protocol_version='1.4', no v14 column/index/table) while keeping the SAME file object!
        let downgrade_js = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1]);
db.exec(`
  PRAGMA foreign_keys = ON;
  BEGIN IMMEDIATE;
  DROP TABLE identity_reader_bindings;
  DROP INDEX identity_open_by_expiry;
  ALTER TABLE identity_agent_credentials DROP COLUMN credential_kind;
  DELETE FROM schema_migrations WHERE version = 14;
  UPDATE daemon_lifecycle_ledger SET control_protocol_version = '1.4';
  PRAGMA user_version = 13;
  COMMIT;
  PRAGMA wal_checkpoint(TRUNCATE);
`);
const uv = db.prepare('PRAGMA user_version').get().user_version;
const ic = db.prepare('PRAGMA integrity_check').get().integrity_check;
const fk = db.prepare('PRAGMA foreign_key_check').all();
db.close();
if (uv !== 13 || ic !== 'ok' || fk.length !== 0) {
  throw new Error(JSON.stringify({ uv, ic, fk }));
}
"#;
        let mut node = Command::new("node");
        isolate_env(&mut node, &h.home);
        let down_out = node
            .args(["--no-warnings", "-e", downgrade_js])
            .arg(h.d.join("mnemosyne.db"))
            .output()
            .unwrap();
        assert!(
            down_out.status.success(),
            "node v13 downgrade failed: {}",
            String::from_utf8_lossy(&down_out.stderr)
        );
        assert!(!h.d.join("mnemosyne.db-wal").exists() && !h.d.join("mnemosyne.db-shm").exists());

        // 3) Normal `daily resume --confirm` MUST reject `parked-upgrade-v1.json` + v13 with `upgrade_required`!
        let lock_diag = fs::read(h.d.join("daemon.lock")).unwrap();
        let blocked = invoke_park_json(&h.home, RESUME, None, 3);
        assert_eq!(blocked["reason"], "upgrade_required");
        assert_eq!(blocked["next"], "resume_upgrade_reissue");
        assert_eq!(fs::read(h.d.join("daemon.lock")).unwrap(), lock_diag);
        assert!(!h.d.join("mnemosyne.db-wal").exists() && !h.d.join("mnemosyne.db-shm").exists());

        // 4) Explicit `daily resume --upgrade --reissue --confirm` upgrades v13->v14 in-place,
        //    reissues first `scoped_reader`, updates Codex/Antigravity config, and boots v14/1.5!
        let upgraded = invoke_park_json(&h.home, RESUME_UPGRADE_REISSUE, None, 0);
        assert_eq!(upgraded["result"], "ready");
        assert_eq!(upgraded["binding"], "switched");
        assert!(!h.f.join("parked-upgrade-v1.json").exists());
        assert!(!h.f.join("reissue-pending-v1.json").exists());
        assert!(!h.f.join("resume-pending-v1.json").exists());

        let slots = active_slot_uuids(&h.d);
        assert_eq!(slots.len(), 1);
        let new_selector = slots[0].clone();
        assert_ne!(new_selector, old_selector);
        assert!(installed_config_text(&h.w, client).contains(&new_selector));
        assert!(!installed_config_text(&h.w, client).contains(&old_selector));

        // 5) `daily status` passes; verify exact post-upgrade DB health, ZERO business-table drift
        //    against `pre_audit.prior`, exact identity/binding/migration deltas, AND blind-read
        //    Chinese memory body/revision/provenance/checkpoint/Git SHA/Chinese FTS over the real
        //    installed Codex/Antigravity stdio bridge — plus normal gen-3 park/resume and
        //    scoped_reader transactional revocation + non-revival on remove-grant/re-grant!
        invoke_daily_json(&h.home, STATUS, 0);
        let profile: Value = serde_json::from_slice(&fs::read(&h.profile).unwrap()).unwrap();
        h.instance = profile["target"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();

        let check_delta_js = r#"
const crypto = require('node:crypto');
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1], { readOnly: true });
const sha = s => crypto.createHash('sha256').update(s).digest('hex');
const rows = sql => db.prepare(sql).all();
const uv = rows('PRAGMA user_version')[0].user_version;
const ic = rows('PRAGMA integrity_check')[0].integrity_check;
const fk = rows('PRAGMA foreign_key_check');
const creds = rows('SELECT credential_id, credential_kind, revoked_at_ms FROM identity_agent_credentials');
const bindings = rows('SELECT credential_id, predecessor_credential_id FROM identity_reader_bindings');
const oldSel = process.argv[2];
const newSel = process.argv[3];
const expectedPrior = process.argv[4];
if (uv !== 14 || ic !== 'ok' || fk.length !== 0) throw new Error('health');
const oldRow = creds.find(c => c.credential_id === oldSel);
const newRow = creds.find(c => c.credential_id === newSel);
if (!oldRow || oldRow.credential_kind !== 'legacy' || oldRow.revoked_at_ms === null) throw new Error('old cred');
if (!newRow || newRow.credential_kind !== 'scoped_reader' || newRow.revoked_at_ms !== null) throw new Error('new cred');
if (bindings.length !== 1 || bindings[0].credential_id !== newSel || bindings[0].predecessor_credential_id !== oldSel) throw new Error('binding');
const bizTables = ['memories','memory_revisions','memory_checkpoints','memory_checkpoint_refs','memory_write_receipts','memory_audit_events','protected_write_outcomes'];
const digest = ts => sha(JSON.stringify(ts.map(t => rows('SELECT * FROM ' + t).map(x => JSON.stringify(x)).sort())));
const postPrior = digest(bizTables);
if (postPrior !== expectedPrior) throw new Error('business row drift: ' + postPrior + ' != ' + expectedPrior);
db.close();
"#;
        let mut node_delta = Command::new("node");
        isolate_env(&mut node_delta, &h.home);
        let delta_out = node_delta
            .args(["--no-warnings", "-e", check_delta_js])
            .arg(h.d.join("mnemosyne.db"))
            .arg(&old_selector)
            .arg(&new_selector)
            .arg(pre_audit["prior"].as_str().unwrap())
            .output()
            .unwrap();
        assert!(
            delta_out.status.success(),
            "post-upgrade delta check failed: {}",
            String::from_utf8_lossy(&delta_out.stderr)
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // Old legacy selector rejected; new scoped_reader blind-reads Chinese memory, revision,
        // provenance, checkpoint, Git SHA, and Chinese FTS!
        rt.block_on(probe_reader_bridge(&h, &old_selector, false));
        rt.block_on(blind_read_seeded_content(&h, &new_selector, &expected));

        // Generation 3: normal park -> parked -> resume -> blind-read with ZERO new credentials!
        let gen2_instance = h.instance.clone();
        invoke_park_json(&h.home, PARK, None, 0);
        h.stop_cleanly_for_teardown();
        invoke_park_json(&h.home, PARKED, None, 0);
        let gen3 = invoke_park_json(&h.home, RESUME, None, 0);
        assert_eq!(gen3["result"], "ready");
        assert_eq!(active_slot_uuids(&h.d), vec![new_selector.clone()]);
        let profile3: Value = serde_json::from_slice(&fs::read(&h.profile).unwrap()).unwrap();
        h.instance = profile3["target"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();
        rt.block_on(blind_read_seeded_content(&h, &new_selector, &expected));

        // Scoped reader transactional revocation + non-revival over real stdio bridge!
        h.admin_run(&["identity", "remove-grant", &h.principal_id, &h.project_id]);
        rt.block_on(probe_reader_bridge(&h, &new_selector, false));
        h.admin_run(&["identity", "grant", &h.principal_id, &h.project_id, "read"]);
        rt.block_on(probe_reader_bridge(&h, &new_selector, false));

        let (gen3_id, _gen3_pid) = h.stop_resumed_instance_strict();
        assert_ne!(gen3_id, gen2_instance);
    }
}

fn query_db_cred_counts(home: &Path, db_path: &Path) -> (i64, i64, i64) {
    let script = r#"
const { pathToFileURL } = require('node:url');
const { DatabaseSync } = require('node:sqlite');
const uri = pathToFileURL(process.argv[1]).href + '?mode=ro&immutable=1';
const db = new DatabaseSync(uri, { readOnly: true });
const total = db.prepare('SELECT COUNT(*) AS c FROM identity_agent_credentials').get().c;
const revoked = db.prepare('SELECT COUNT(*) AS c FROM identity_agent_credentials WHERE revoked_at_ms IS NOT NULL').get().c;
const uv = db.prepare('PRAGMA user_version').get().user_version;
db.close();
process.stdout.write(JSON.stringify({ total, revoked, uv }));
"#;
    let mut cmd = Command::new("node");
    isolate_env(&mut cmd, home);
    let out = cmd
        .args(["--no-warnings", "-e", script])
        .arg(db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "query_db_cred_counts failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    (
        v["total"].as_i64().unwrap(),
        v["revoked"].as_i64().unwrap(),
        v["uv"].as_i64().unwrap(),
    )
}

fn downgrade_db_to_v13_in_place(home: &Path, db_path: &Path) {
    let downgrade_js = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1]);
db.exec(`
  PRAGMA foreign_keys = ON;
  BEGIN IMMEDIATE;
  DROP TABLE identity_reader_bindings;
  DROP INDEX identity_open_by_expiry;
  ALTER TABLE identity_agent_credentials DROP COLUMN credential_kind;
  DELETE FROM schema_migrations WHERE version = 14;
  UPDATE daemon_lifecycle_ledger SET control_protocol_version = '1.4';
  PRAGMA user_version = 13;
  COMMIT;
  PRAGMA wal_checkpoint(TRUNCATE);
`);
const uv = db.prepare('PRAGMA user_version').get().user_version;
const ic = db.prepare('PRAGMA integrity_check').get().integrity_check;
const fk = db.prepare('PRAGMA foreign_key_check').all();
db.close();
if (uv !== 13 || ic !== 'ok' || fk.length !== 0) {
  throw new Error(JSON.stringify({ uv, ic, fk }));
}
"#;
    let mut node = Command::new("node");
    isolate_env(&mut node, home);
    let out = node
        .args(["--no-warnings", "-e", downgrade_js])
        .arg(db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node v13 downgrade failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn send_child_frame_raw(w: &mut impl std::io::Write, frame_json: &str) {
    let body = format!("[1,{frame_json}]");
    let len = (body.len() as u32).to_be_bytes();
    w.write_all(&len).unwrap();
    w.write_all(body.as_bytes()).unwrap();
    w.flush().unwrap();
}

fn recv_child_frame(r: &mut impl std::io::Read) -> Option<Value> {
    let mut size = [0u8; 4];
    if r.read_exact(&mut size).is_err() {
        return None;
    }
    let n = u32::from_be_bytes(size) as usize;
    let mut buf = vec![0u8; n];
    if r.read_exact(&mut buf).is_err() {
        return None;
    }
    let v: Value = serde_json::from_slice(&buf).ok()?;
    Some(v[1].clone())
}

fn spawn_maintenance_child(home: &Path) -> std::process::Child {
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, home);
    cmd.arg("__daily-resume-child")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[allow(clippy::too_many_arguments)]
fn build_offline_reissue_pending_json(
    mode: &str,
    op_id: Uuid,
    h: &SyntheticParkHarness,
    handoff_path: &Path,
    old_sel: &str,
    new_sel: &str,
    auth_version: i64,
    approved_ttl_seconds: u32,
    db_key_override: Option<&str>,
) -> String {
    let profile_bytes = fs::read(&h.profile).unwrap();
    let handoff_bytes = fs::read(handoff_path).unwrap();
    let old_cfg = installed_config_text(&h.w, "codex");
    let new_cfg = old_cfg.replace(old_sel, new_sel);
    let old_slot =
        h.d.join("agent-credentials")
            .join(format!("{old_sel}.token"));
    let db_key = db_key_override
        .map(str::to_owned)
        .unwrap_or_else(|| managed_key(&h.d.join("mnemosyne.db"), false).unwrap());
    format!(
        "{{\"version\":1,\"mode\":\"{mode}\",\"operation_id\":\"{op_id}\",\"instance_id\":\"{}\",\"profile_key\":\"{}\",\"profile_sha256\":\"{}\",\"handoff_key\":\"{}\",\"handoff_sha256\":\"{}\",\"database_key\":\"{db_key}\",\"config_lock_key\":\"{}\",\"old_delivery_sha256\":\"{}\",\"old_credential_id\":\"{old_sel}\",\"old_slot_key\":\"{}\",\"new_credential_id\":\"{new_sel}\",\"old_file_digests\":[\"{}\"],\"new_file_digests\":[\"{}\"],\"extra_args\":[\"--idle-timeout-secs\",\"45\",\"--max-runtime-secs\",\"90\",\"--exit-on-auth-failure\"],\"auth_version\":{auth_version},\"approved_ttl_seconds\":{approved_ttl_seconds}}}",
        h.instance,
        managed_key(&h.profile, false).unwrap(),
        sha256_hex(&profile_bytes),
        managed_key(handoff_path, false).unwrap(),
        sha256_hex(&handoff_bytes),
        managed_key(&h.d.join("workspace-config.lock"), false).unwrap(),
        current_delivery_sha256(&h.d, &h.principal_id),
        managed_key(&old_slot, false).unwrap(),
        sha256_hex(old_cfg.as_bytes()),
        sha256_hex(new_cfg.as_bytes()),
    )
}

#[test]
fn e3c_offline_stopped_evidence_and_reconcile_regressions() {
    // 1A) Exact Codex Finding 1 repro: after valid Codex park, append 1 trailing space to
    //     `shutdown.json` (still valid JSON, same file object, SHA-256 changed!) ->
    //     `daily resume --reissue --confirm` MUST reject BEFORE writing any DB row, slot, or pending!
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();
        invoke_park_json(&h.home, PARKED, None, 0);

        let shutdown_path = h.runtime_instance_dir().join("shutdown.json");
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&shutdown_path)
            .unwrap();
        f.write_all(b" ").unwrap();
        f.sync_all().unwrap();
        drop(f);

        let lock_before = fs::read(h.d.join("daemon.lock")).unwrap();
        let res = invoke_park_json(&h.home, RESUME_REISSUE, None, -1);
        assert_ne!(res["result"], "ready", "tampered shutdown.json MUST fail!");
        let (total, revoked, _) = query_db_cred_counts(&h.home, &h.d.join("mnemosyne.db"));
        assert_eq!(
            (total, revoked),
            (1, 0),
            "DB MUST NOT be mutated on tampered shutdown.json!"
        );
        assert_eq!(active_slot_uuids(&h.d), vec![old_sel.clone()]);
        assert!(!h.f.join("reissue-pending-v1.json").exists());
        assert_eq!(fs::read(h.d.join("daemon.lock")).unwrap(), lock_before);
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));
    }

    // 1B) Swapped DB file (same bytes, different object key!) -> offline reissue MUST reject with
    //     ZERO DB mutations, 1 slot, no pending!
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();

        let db_path = h.d.join("mnemosyne.db");
        let db_bytes = fs::read(&db_path).unwrap();
        write_private_file_atomic(&db_path, &db_bytes).unwrap();

        let res = invoke_park_json(&h.home, RESUME_REISSUE, None, -1);
        assert_ne!(res["result"], "ready");
        let (total, revoked, _) = query_db_cred_counts(&h.home, &db_path);
        assert_eq!((total, revoked), (1, 0));
        assert_eq!(active_slot_uuids(&h.d), vec![old_sel]);
        assert!(!h.f.join("reissue-pending-v1.json").exists());
    }

    // 1C) Tampered/wrong-selector old `.token` slot before offline reissue -> MUST reject with
    //     ZERO DB mutations and MUST NOT delete the tampered slot!
    //     (Same-bytes different-object replacement AFTER prepare is ALSO tested in 1D-iii below!)
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();

        let old_slot =
            h.d.join("agent-credentials")
                .join(format!("{old_sel}.token"));
        write_private_file_atomic(&old_slot, "0".repeat(64).as_bytes()).unwrap();
        let tampered_key = managed_key(&old_slot, false).unwrap();

        let res = invoke_park_json(&h.home, RESUME_REISSUE, None, -1);
        assert_ne!(res["result"], "ready");
        let (total, revoked, _) = query_db_cred_counts(&h.home, &h.d.join("mnemosyne.db"));
        assert_eq!((total, revoked), (1, 0));
        assert_eq!(managed_key(&old_slot, false).unwrap(), tampered_key);
        assert!(!h.f.join("reissue-pending-v1.json").exists());
    }

    // 1D + 1E) Direct maintenance child intent gate (missing & mismatched `reissue-pending-v1.json`)
    //          + Offline Committed-DB Reconcile SUCCESS + Offline Findings 3, 4, 5 (incl. expired
    //          new cred with missing slot!) + Final `daily resume --confirm`!
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let initial_instance = h.instance.clone();
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();
        invoke_park_json(&h.home, PARKED, None, 0);

        let db_path = h.d.join("mnemosyne.db");
        let ip = h.f.join("reissue-pending-v1.json");

        // 1D-i: Maintenance child MUST reject `ReissueCommit` when `reissue-pending-v1.json` is MISSING!
        {
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            let op_id = Uuid::new_v4();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissuePrepare\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"operation_id\":\"{op_id}\",\"allow_previous_control\":false,\"millis\":10000}}}}"
                ),
            );
            let prep = recv_child_frame(&mut cout).unwrap();
            let new_sel = prep["ReissuePrepared"]["new_credential_id"]
                .as_str()
                .unwrap()
                .to_owned();
            // Send ReissueCommit WITHOUT publishing `reissue-pending-v1.json`!
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissueCommit\":{{\"b\":\"{b}\",\"operation_id\":\"{op_id}\",\"new_credential_id\":\"{new_sel}\",\"pending_key\":\"1:1\",\"pending_sha256\":\"{}\"}}}}",
                    "0".repeat(64)
                ),
            );
            assert!(recv_child_frame(&mut cout).is_none());
            drop(cin);
            let status = child.wait().unwrap();
            assert!(
                !status.success(),
                "child MUST fail when pending is missing!"
            );
            let (total, revoked, _) = query_db_cred_counts(&h.home, &db_path);
            assert_eq!((total, revoked), (1, 0));
            assert_eq!(active_slot_uuids(&h.d), vec![old_sel.clone()]);
        }

        // 1D-ii: Maintenance child MUST reject `ReissueCommit` when `reissue-pending-v1.json` has
        //        a DIFFERENT `operation_id` (conflicting intent)!
        {
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            let op_id = Uuid::new_v4();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissuePrepare\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"operation_id\":\"{op_id}\",\"allow_previous_control\":false,\"millis\":10000}}}}"
                ),
            );
            let prep = recv_child_frame(&mut cout).unwrap();
            let new_sel = prep["ReissuePrepared"]["new_credential_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let av = prep["ReissuePrepared"]["auth_version"].as_i64().unwrap();
            let ttl = prep["ReissuePrepared"]["approved_ttl_seconds"]
                .as_u64()
                .unwrap() as u32;
            // Publish pending with a WRONG operation_id!
            let wrong_pending = build_offline_reissue_pending_json(
                "offline",
                Uuid::new_v4(),
                &h,
                &h.handoff,
                &old_sel,
                &new_sel,
                av,
                ttl,
                None,
            );
            write_private_file_atomic(&ip, wrong_pending.as_bytes()).unwrap();
            let pk = managed_key(&ip, false).unwrap();
            let ps = sha256_hex(wrong_pending.as_bytes());
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissueCommit\":{{\"b\":\"{b}\",\"operation_id\":\"{op_id}\",\"new_credential_id\":\"{new_sel}\",\"pending_key\":\"{pk}\",\"pending_sha256\":\"{ps}\"}}}}"
                ),
            );
            assert!(recv_child_frame(&mut cout).is_none());
            drop(cin);
            let status = child.wait().unwrap();
            assert!(!status.success(), "child MUST fail on mismatched intent!");
            let (total, revoked, _) = query_db_cred_counts(&h.home, &db_path);
            assert_eq!((total, revoked), (1, 0));
            assert_eq!(active_slot_uuids(&h.d), vec![old_sel.clone()]);
            fs::remove_file(&ip).unwrap();
        }

        // 1D-iii: Maintenance child MUST reject `ReissueCommit` when old `.token` is replaced with
        //         identical bytes (different object key) AFTER `ReissuePrepare` + pending publication!
        {
            let old_slot =
                h.d.join("agent-credentials")
                    .join(format!("{old_sel}.token"));
            let old_slot_bytes = fs::read(&old_slot).unwrap();
            let old_slot_orig = h.home.join(format!("{old_sel}.token.orig_pre"));
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            let op_id = Uuid::new_v4();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissuePrepare\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"operation_id\":\"{op_id}\",\"allow_previous_control\":false,\"millis\":10000}}}}"
                ),
            );
            let prep = recv_child_frame(&mut cout).unwrap();
            let new_sel = prep["ReissuePrepared"]["new_credential_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let av = prep["ReissuePrepared"]["auth_version"].as_i64().unwrap();
            let ttl = prep["ReissuePrepared"]["approved_ttl_seconds"]
                .as_u64()
                .unwrap() as u32;
            let p_str = build_offline_reissue_pending_json(
                "offline", op_id, &h, &h.handoff, &old_sel, &new_sel, av, ttl, None,
            );
            write_private_file_atomic(&ip, p_str.as_bytes()).unwrap();
            let pk = managed_key(&ip, false).unwrap();
            let ps = sha256_hex(p_str.as_bytes());
            // Swap old_slot with identical bytes (different object key!) right before ReissueCommit!
            fs::rename(&old_slot, &old_slot_orig).unwrap();
            write_private_file_atomic(&old_slot, &old_slot_bytes).unwrap();
            let swapped_key = managed_key(&old_slot, false).unwrap();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissueCommit\":{{\"b\":\"{b}\",\"operation_id\":\"{op_id}\",\"new_credential_id\":\"{new_sel}\",\"pending_key\":\"{pk}\",\"pending_sha256\":\"{ps}\"}}}}"
                ),
            );
            assert!(recv_child_frame(&mut cout).is_none());
            drop(cin);
            assert!(!child.wait().unwrap().success());
            let (total, revoked, _) = query_db_cred_counts(&h.home, &db_path);
            assert_eq!(
                (total, revoked),
                (1, 0),
                "child MUST NOT commit on drifted old slot!"
            );
            assert_eq!(managed_key(&old_slot, false).unwrap(), swapped_key);
            fs::remove_file(&old_slot).unwrap();
            fs::rename(&old_slot_orig, &old_slot).unwrap();
            fs::remove_file(&ip).unwrap();
        }

        // 1E) Drive legitimate offline DB commit via maintenance child (stopping BEFORE workspace
        //     config replacement and old slot cleanup), then verify offline Findings 3, 4, 5 AND
        //     offline reconcile SUCCESS + final `daily resume --confirm`!
        let new_sel: String;
        let valid_pending_str: String;
        let bad_db_pending_str: String;
        {
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            let op_id = Uuid::new_v4();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissuePrepare\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"operation_id\":\"{op_id}\",\"allow_previous_control\":false,\"millis\":10000}}}}"
                ),
            );
            let prep = recv_child_frame(&mut cout).unwrap();
            new_sel = prep["ReissuePrepared"]["new_credential_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let av = prep["ReissuePrepared"]["auth_version"].as_i64().unwrap();
            let ttl = prep["ReissuePrepared"]["approved_ttl_seconds"]
                .as_u64()
                .unwrap() as u32;
            valid_pending_str = build_offline_reissue_pending_json(
                "offline", op_id, &h, &h.handoff, &old_sel, &new_sel, av, ttl, None,
            );
            let profile_key = managed_key(&h.profile, false).unwrap();
            bad_db_pending_str = build_offline_reissue_pending_json(
                "offline",
                op_id,
                &h,
                &h.handoff,
                &old_sel,
                &new_sel,
                av,
                ttl,
                Some(&profile_key),
            );
            write_private_file_atomic(&ip, valid_pending_str.as_bytes()).unwrap();
            let pk = managed_key(&ip, false).unwrap();
            let ps = sha256_hex(valid_pending_str.as_bytes());
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissueCommit\":{{\"b\":\"{b}\",\"operation_id\":\"{op_id}\",\"new_credential_id\":\"{new_sel}\",\"pending_key\":\"{pk}\",\"pending_sha256\":\"{ps}\"}}}}"
                ),
            );
            let committed = recv_child_frame(&mut cout).unwrap();
            assert_eq!(
                committed["ReissueCommitted"]["new_credential_id"].as_str(),
                Some(new_sel.as_str())
            );
            drop(cin);
            assert!(child.wait().unwrap().success());
        }
        assert_eq!(query_db_cred_counts(&h.home, &db_path), (2, 1, 14));
        assert_eq!(active_slot_uuids(&h.d).len(), 2);
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));

        // Offline Finding 3: wrong `database_key` in pending MUST be rejected (`binding_changed`)!
        write_private_file_atomic(&ip, bad_db_pending_str.as_bytes()).unwrap();
        assert_eq!(
            invoke_park_json(&h.home, RECONCILE, None, 3)["reason"],
            "binding_changed"
        );
        assert!(ip.exists());
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));
        write_private_file_atomic(&ip, valid_pending_str.as_bytes()).unwrap();

        // Offline Finding 5: missing NEW `.token` slot MUST fail (`new_slot_missing`) BEFORE
        // mutating config, deleting old slot, or updating handoff — EVEN WHEN new cred is expired!
        let new_slot =
            h.d.join("agent-credentials")
                .join(format!("{new_sel}.token"));
        let new_slot_bak = h.home.join(format!("{new_sel}.token.bak"));
        fs::rename(&new_slot, &new_slot_bak).unwrap();
        let rec_miss = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_miss["reason"], "new_slot_missing");
        assert_eq!(rec_miss["next"], "inspect");
        assert_eq!(active_slot_uuids(&h.d), vec![old_sel.clone()]);
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));
        assert!(ip.exists());

        // Backdate `new_sel.expires_at_ms` into the past while `new_slot` is STILL missing ->
        // MUST STILL report `new_slot_missing` (NEVER ignore missing slot because expired!).
        let mut orig_exp_js = Command::new("node");
        isolate_env(&mut orig_exp_js, &h.home);
        let saved_exp_out = orig_exp_js
            .args([
                "--no-warnings",
                "-e",
                r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1]);
const row = db.prepare('SELECT issued_at_ms, expires_at_ms FROM identity_agent_credentials WHERE credential_id = ?').get(process.argv[2]);
db.prepare('UPDATE identity_agent_credentials SET issued_at_ms = 1000, expires_at_ms = 2000 WHERE credential_id = ?').run(process.argv[2]);
db.exec('PRAGMA wal_checkpoint(TRUNCATE);');
db.close();
process.stdout.write(JSON.stringify([row.issued_at_ms, row.expires_at_ms]));
"#,
            ])
            .arg(&db_path)
            .arg(&new_sel)
            .output()
            .unwrap();
        assert!(
            saved_exp_out.status.success(),
            "backdate failed: {}",
            String::from_utf8_lossy(&saved_exp_out.stderr)
        );
        let saved_times = String::from_utf8(saved_exp_out.stdout).unwrap();

        let rec_exp_miss = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_exp_miss["reason"], "new_slot_missing");
        assert_eq!(active_slot_uuids(&h.d), vec![old_sel.clone()]);
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));
        assert!(ip.exists());

        // Restore `issued_at_ms` + `expires_at_ms` and `new_slot`!
        let mut restore_exp_js = Command::new("node");
        isolate_env(&mut restore_exp_js, &h.home);
        assert!(
            restore_exp_js
                .args([
                    "--no-warnings",
                    "-e",
                    r#"
const { DatabaseSync } = require('node:sqlite');
const [iss, exp] = JSON.parse(process.argv[3]);
const db = new DatabaseSync(process.argv[1]);
db.prepare('UPDATE identity_agent_credentials SET issued_at_ms = ?, expires_at_ms = ? WHERE credential_id = ?').run(iss, exp, process.argv[2]);
db.exec('PRAGMA wal_checkpoint(TRUNCATE);');
db.close();
"#,
                ])
                .arg(&db_path)
                .arg(&new_sel)
                .arg(&saved_times)
                .output()
                .unwrap()
                .status
                .success()
        );
        fs::rename(&new_slot_bak, &new_slot).unwrap();

        // Offline Finding 4: replaced old `.token` (same bytes, different object) MUST fail
        // (`old_slot_changed`) without deleting the replaced file or mutating config!
        let old_slot =
            h.d.join("agent-credentials")
                .join(format!("{old_sel}.token"));
        let old_slot_bytes = fs::read(&old_slot).unwrap();
        let old_slot_bak = h.home.join(format!("{old_sel}.token.orig"));
        fs::rename(&old_slot, &old_slot_bak).unwrap();
        write_private_file_atomic(&old_slot, &old_slot_bytes).unwrap();
        let swapped_old_key = managed_key(&old_slot, false).unwrap();
        let rec_old_ch = invoke_park_json(&h.home, RECONCILE, None, 3);
        assert_eq!(rec_old_ch["reason"], "old_slot_changed");
        assert_eq!(rec_old_ch["next"], "inspect");
        assert_eq!(managed_key(&old_slot, false).unwrap(), swapped_old_key);
        assert!(installed_config_text(&h.w, "codex").contains(&old_sel));
        assert!(ip.exists());
        fs::remove_file(&old_slot).unwrap();
        fs::rename(&old_slot_bak, &old_slot).unwrap();

        // Offline Reconcile SUCCESS!
        let rec_ok = invoke_park_json(&h.home, RECONCILE, None, 0);
        assert_eq!(rec_ok["result"], "parked");
        assert_eq!(rec_ok["reason"], "reissue_parked_completed");
        assert!(!ip.exists());
        assert_eq!(active_slot_uuids(&h.d), vec![new_sel.clone()]);
        assert!(installed_config_text(&h.w, "codex").contains(&new_sel));
        assert!(!installed_config_text(&h.w, "codex").contains(&old_sel));

        // Parked check & normal `daily resume --confirm` MUST now succeed cleanly!
        invoke_park_json(&h.home, PARKED, None, 0);
        let resumed = invoke_park_json(&h.home, RESUME, None, 0);
        assert_eq!(resumed["result"], "ready");
        assert_eq!(resumed["binding"], "switched");
        let profile: Value = serde_json::from_slice(&fs::read(&h.profile).unwrap()).unwrap();
        h.instance = profile["target"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(probe_reader_bridge(&h, &old_sel, false));
        rt.block_on(probe_reader_bridge(&h, &new_sel, true));
        let (resumed_id, _resumed_pid) = h.stop_resumed_instance_strict();
        assert_ne!(resumed_id, initial_instance);
    }
}

#[test]
fn e3c_delivery_object_drift_upgrade_continuation_and_legacy_pending() {
    // 3A) Finding 3 (`install.rs` object-identity guards): same-bytes different-object replacement
    //     of managed files (`.codex/config.toml`, `workspace-config-v1.json`, AND unchanged
    //     Antigravity `plugin.json`) MUST be rejected without overwriting the drifted object!
    let replace_same_bytes_new_object = |target: &Path| {
        let bytes = fs::read(target).unwrap();
        let tmp = target.with_file_name(format!(".swap-{}", Uuid::new_v4()));
        fs::write(&tmp, &bytes).unwrap();
        fs::rename(&tmp, target).unwrap();
        bytes
    };
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let cfg_path = h.w.join(".codex/config.toml");
        let orig_cfg_key = managed_key(&cfg_path, false).unwrap();
        let cfg_bytes = replace_same_bytes_new_object(&cfg_path);
        let swapped_cfg_key = managed_key(&cfg_path, false).unwrap();
        assert_ne!(swapped_cfg_key, orig_cfg_key);

        let r1 = invoke_daily_json(&h.home, REISSUE, -1);
        assert_ne!(r1["result"], "reissued");
        assert_eq!(
            managed_key(&cfg_path, false).unwrap(),
            swapped_cfg_key,
            "same-bytes different-object config.toml MUST NOT be overwritten!"
        );
        assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes);
        h.stop_cleanly_for_teardown();
    }
    {
        let mut h = SyntheticParkHarness::build("antigravity", None);
        let plugin_path = h.w.join(".agents/plugins/mnem-r/plugin.json");
        let orig_plugin_key = managed_key(&plugin_path, false).unwrap();
        let _plugin_bytes = replace_same_bytes_new_object(&plugin_path);
        let swapped_plugin_key = managed_key(&plugin_path, false).unwrap();
        assert_ne!(swapped_plugin_key, orig_plugin_key);

        let r1 = invoke_daily_json(&h.home, REISSUE, -1);
        assert_ne!(r1["result"], "reissued");
        assert_eq!(
            managed_key(&plugin_path, false).unwrap(),
            swapped_plugin_key,
            "same-bytes different-object unchanged plugin.json MUST NOT be overwritten!"
        );
        h.stop_cleanly_for_teardown();
    }

    // 3B) Upgrade-already-reissued-before-resume continuation:
    //     After v13->v14 migration AND first `scoped_reader` offline reissue complete (interrupting
    //     BEFORE starting daemon B), running `daily resume --upgrade --reissue --confirm` MUST boot
    //     v14/1.5 cleanly WITHOUT issuing a duplicate second `scoped_reader`!
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let initial_instance = h.instance.clone();
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();

        let upgrade_handoff = h.f.join("parked-upgrade-v1.json");
        fs::rename(&h.handoff, &upgrade_handoff).unwrap();
        let db_path = h.d.join("mnemosyne.db");
        downgrade_db_to_v13_in_place(&h.home, &db_path);

        // Step 1: Migrate v13 -> v14 via maintenance child.
        {
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"UpgradeV13\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"millis\":10000}}}}"
                ),
            );
            let upg = recv_child_frame(&mut cout).unwrap();
            assert_eq!(upg["Upgraded"]["skip_reissue"], json!(false));
            drop(cin);
            assert!(child.wait().unwrap().success());
        }

        // Step 2: Execute offline reissue + offline reconcile (leaving `parked-upgrade-v1.json`
        //         with updated delivery digest, boot head STILL `1.4`, active `scoped_reader` `sel_1`!).
        let ip = h.f.join("reissue-pending-v1.json");
        let sel_1: String;
        {
            let mut child = spawn_maintenance_child(&h.home);
            let mut cin = child.stdin.take().unwrap();
            let mut cout = child.stdout.take().unwrap();
            let hello = recv_child_frame(&mut cout).unwrap();
            let b = hello["Hello"]["b"].as_str().unwrap().to_owned();
            let ch = hello["Hello"]["challenge"].as_str().unwrap().to_owned();
            let op_id = Uuid::new_v4();
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissuePrepare\":{{\"b\":\"{b}\",\"challenge\":\"{ch}\",\"operation_id\":\"{op_id}\",\"allow_previous_control\":true,\"millis\":10000}}}}"
                ),
            );
            let prep = recv_child_frame(&mut cout).unwrap();
            sel_1 = prep["ReissuePrepared"]["new_credential_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let av = prep["ReissuePrepared"]["auth_version"].as_i64().unwrap();
            let ttl = prep["ReissuePrepared"]["approved_ttl_seconds"]
                .as_u64()
                .unwrap() as u32;
            let pending_str = build_offline_reissue_pending_json(
                "upgrade",
                op_id,
                &h,
                &upgrade_handoff,
                &old_sel,
                &sel_1,
                av,
                ttl,
                None,
            );
            write_private_file_atomic(&ip, pending_str.as_bytes()).unwrap();
            let pk = managed_key(&ip, false).unwrap();
            let ps = sha256_hex(pending_str.as_bytes());
            send_child_frame_raw(
                &mut cin,
                &format!(
                    "{{\"ReissueCommit\":{{\"b\":\"{b}\",\"operation_id\":\"{op_id}\",\"new_credential_id\":\"{sel_1}\",\"pending_key\":\"{pk}\",\"pending_sha256\":\"{ps}\"}}}}"
                ),
            );
            let committed = recv_child_frame(&mut cout).unwrap();
            assert_eq!(
                committed["ReissueCommitted"]["new_credential_id"].as_str(),
                Some(sel_1.as_str())
            );
            drop(cin);
            assert!(child.wait().unwrap().success());
        }
        assert_eq!(
            invoke_park_json(&h.home, RECONCILE, None, 0)["reason"],
            "reissue_parked_completed"
        );
        assert_eq!(active_slot_uuids(&h.d), vec![sel_1.clone()]);
        assert_eq!(query_db_cred_counts(&h.home, &db_path), (2, 1, 14));

        // Step 3: Continuation via `daily resume --upgrade --reissue --confirm` MUST boot cleanly
        //         AND reuse `sel_1` WITHOUT issuing a duplicate second `scoped_reader`!
        let cont = invoke_park_json(&h.home, RESUME_UPGRADE_REISSUE, None, 0);
        assert_eq!(cont["result"], "ready");
        assert_eq!(cont["binding"], "switched");
        assert!(!upgrade_handoff.exists());
        assert_eq!(
            active_slot_uuids(&h.d),
            vec![sel_1.clone()],
            "continuation MUST NOT issue a duplicate scoped_reader!"
        );
        assert_eq!(
            query_db_cred_counts(&h.home, &db_path),
            (2, 1, 14),
            "DB credential total/revoked MUST stay (2, 1) without duplicate issuance!"
        );
        let profile: Value = serde_json::from_slice(&fs::read(&h.profile).unwrap()).unwrap();
        h.instance = profile["target"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(probe_reader_bridge(&h, &sel_1, true));
        let (resumed_id, _resumed_pid) = h.stop_resumed_instance_strict();
        assert_ne!(resumed_id, initial_instance);
    }

    // 3C) Legacy 1.4/v13 `resume-pending-v1.json` offline discard compatibility:
    //     On a v13 parked fixture with an unpromoted `resume-pending-v1.json`, `daily reconcile --confirm`
    //     MUST discard `resume-pending-v1.json` cleanly (`original_handoff_preserved`) without migrating v13!
    {
        let mut h = SyntheticParkHarness::build("codex", None);
        let old_sel = h.credential_id.clone();
        assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
        h.stop_cleanly_for_teardown();

        let db_path = h.d.join("mnemosyne.db");
        downgrade_db_to_v13_in_place(&h.home, &db_path);

        let profile_bytes = fs::read(&h.profile).unwrap();
        let candidate = Uuid::new_v4();
        let next_profile_str = String::from_utf8(profile_bytes.clone())
            .unwrap()
            .replace(&h.instance, &candidate.to_string());
        let handoff_bytes = fs::read(&h.handoff).unwrap();
        let old_slot =
            h.d.join("agent-credentials")
                .join(format!("{old_sel}.token"));
        let resume_pending_str = format!(
            "{{\"version\":1,\"attempt\":\"{}\",\"previous\":\"{}\",\"candidate\":\"{candidate}\",\"profile_key\":\"{}\",\"profile_sha256\":\"{}\",\"next_profile_sha256\":\"{}\",\"handoff_key\":\"{}\",\"handoff_sha256\":\"{}\",\"database_key\":\"{}\",\"config_lock_key\":\"{}\",\"delivery_sha256\":\"{}\",\"old_auth_key\":\"{}\",\"agent_slot_key\":\"{}\"}}",
            Uuid::new_v4(),
            h.instance,
            managed_key(&h.profile, false).unwrap(),
            sha256_hex(&profile_bytes),
            sha256_hex(next_profile_str.as_bytes()),
            managed_key(&h.handoff, false).unwrap(),
            sha256_hex(&handoff_bytes),
            managed_key(&db_path, false).unwrap(),
            managed_key(&h.d.join("workspace-config.lock"), false).unwrap(),
            current_delivery_sha256(&h.d, &h.principal_id),
            managed_key(&h.runtime_instance_dir().join("auth.token"), false).unwrap(),
            managed_key(&old_slot, false).unwrap(),
        );
        let rp = h.f.join("resume-pending-v1.json");
        write_private_file_atomic(&rp, resume_pending_str.as_bytes()).unwrap();

        let rec = invoke_park_json(&h.home, RECONCILE, None, 0);
        assert_eq!(rec["result"], "parked");
        assert_eq!(rec["reason"], "original_handoff_preserved");
        assert!(
            !rp.exists(),
            "legacy v13 resume-pending-v1.json MUST be discarded!"
        );
        assert!(
            h.handoff.exists(),
            "original parked-v1.json MUST be preserved!"
        );
        let (_, _, uv) = query_db_cred_counts(&h.home, &db_path);
        assert_eq!(
            uv, 13,
            "v13 DB MUST NOT be mutated during reconcile discard!"
        );
    }
}

#[test]
fn e3c_teardown_stops_resumed_daemon_and_releases_lock_before_cleanup() {
    let mut h = SyntheticParkHarness::new("codex");
    let initial_instance = h.instance.clone();
    let initial_pid = h.daemon.0.as_ref().unwrap().id();
    let temp_root = h._temp.0.clone();
    let ws_root = h._ws_temp.0.clone();
    let lock_path = h.d.join("daemon.lock");
    let ep_path = h.runtime_instance_dir().join("endpoint.json");

    // 1) Park & stop original child handle -> `h.daemon.0` is now `None`, original PID exited.
    assert_eq!(invoke_park_json(&h.home, PARK, None, 0)["result"], "parked");
    h.stop_cleanly_for_teardown();
    assert!(h.daemon.0.is_none());
    assert!(!is_exact_pid_running(initial_pid));
    assert!(!ep_path.exists());

    // 2) Resume detached Daemon B -> `h.daemon.0` remains `None`, live endpoint has new instance + PID,
    //    and `daemon.lock` is actively held by Daemon B!
    assert_eq!(
        invoke_park_json(&h.home, RESUME, None, 0)["result"],
        "ready"
    );
    assert!(h.daemon.0.is_none());
    let ep = h
        .read_live_endpoint()
        .expect("resumed detached daemon must publish live endpoint.json");
    let resumed_instance = ep.instance_id.to_string();
    let resumed_pid = ep.pid;
    assert_ne!(resumed_instance, initial_instance);
    assert_ne!(resumed_pid, initial_pid);
    assert!(is_exact_pid_running(resumed_pid));
    {
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(
            lock_file.try_lock().is_err(),
            "resumed daemon must hold daemon.lock before teardown"
        );
    }

    // 3) Calling `stop_cleanly_for_teardown()` MUST stop the detached resumed Daemon B via
    //    `stop --expect-instance`, remove endpoint.json, release daemon.lock, and wait for
    //    exact `resumed_pid` exit BEFORE temp directory deletion!
    h.stop_cleanly_for_teardown();
    assert_eq!(h.instance, resumed_instance);
    assert!(
        !ep_path.exists(),
        "endpoint.json must be gone after teardown"
    );
    assert!(
        !is_exact_pid_running(resumed_pid),
        "resumed daemon pid={resumed_pid} must have exited before harness drop!"
    );
    {
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        lock_file
            .try_lock()
            .expect("daemon.lock must be free after teardown");
        let _ = lock_file.unlock();
    }

    // 4) Dropping the harness MUST cleanly delete BOTH synthetic temp roots with zero leftovers!
    drop(h);
    assert!(
        !temp_root.exists(),
        "fixture temp dir must be fully removed after clean daemon exit: {}",
        temp_root.display()
    );
    assert!(
        !ws_root.exists(),
        "fixture workspace temp dir must be fully removed: {}",
        ws_root.display()
    );
}
