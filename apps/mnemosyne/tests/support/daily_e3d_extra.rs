//! Failure isolation and long-lived shared installations, using only synthetic file slots.
use super::{
    daily_park::{SyntheticParkHarness, dir_snapshot, e3b_driver, isolate_env},
    *,
};
use mnemosyne_platform::workspace::managed_key;

const CLIENTS: [&str; 2] = ["codex", "antigravity"];
const PLUGIN: &str = ".agents/plugins/mnem-r";
const TTL_MS: [i64; 2] = [600_000, 86_400_000];

fn daily(h: &SyntheticParkHarness, args: &[&str], code: i32) -> Value {
    let v = daily_report(h, args, code);
    if args != ["reissue", "--confirm"] {
        assert_eq!(v["version"], 2);
        assert_eq!(v["pending"], false);
    }
    v
}

fn daily_report(h: &SyntheticParkHarness, args: &[&str], code: i32) -> Value {
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, &h.home);
    let out = cmd.args(["--json", "daily"]).args(args).output().unwrap();
    assert!(out.stderr.is_empty() && out.stdout.len() <= 4096);
    let raw = std::str::from_utf8(&out.stdout).unwrap();
    assert_eq!(raw.lines().count(), 1);
    for secret in [
        "SENTINEL",
        &h.project_id,
        &h.principal_id,
        &h.credential_id,
        &h.workspace_id,
    ] {
        assert!(!raw.contains(secret));
    }
    let v: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?} {v}");
    v
}

fn pair() -> (SyntheticParkHarness, Value) {
    let mut expected = Value::Null;
    let h = SyntheticParkHarness::build(CLIENTS[0], Some(&mut expected));
    daily(&h, &["reissue", "--confirm"], 0);
    let added = daily(&h, &["add", "--client", CLIENTS[1], "--confirm"], 0);
    assert_eq!(added["result"], "added");
    assert_eq!(added["approved_ttl_seconds"], TTL_MS[1] / 1000);
    (h, expected)
}

#[test]
fn legacy_second_install_conflicts_and_low_level_edits_cannot_bypass_v2() {
    let mut h = SyntheticParkHarness::new(CLIENTS[0]);
    let peer = h.admin_run(&["identity", "create-agent"]);
    let principal = peer["principal_id"].as_str().unwrap();
    h.admin_run(&["identity", "grant", principal, &h.project_id, "read"]);
    let issued = h.admin_run(&[
        "identity",
        "issue-credential",
        principal,
        "--ttl-seconds",
        "600",
    ]);
    let id = issued["credential_id"].as_str().unwrap();
    let snapshot = || {
        (
            dir_snapshot(&h.w),
            dir_snapshot(&h.f),
            dir_snapshot(&h.d.join("agent-credentials")),
            file(&h.d.join("workspace-config-v1.json")),
        )
    };
    let blocked_edit = |action: &str, client: &str, selector: &str| {
        let mut cmd = cli_command(
            &h.d,
            Some(&h.r),
            None,
            &[
                "workspace-config",
                action,
                "--client",
                client,
                "--root",
                h.w.to_str().unwrap(),
                "--project-id",
                &h.project_id,
                "--workspace-id",
                &h.workspace_id,
                "--role",
                "read",
                "--agent-credential",
                selector,
                "--confirm",
            ],
        );
        isolate_env(&mut cmd, &h.home);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            std::str::from_utf8(&out.stderr).unwrap().trim(),
            "workspace-config: configuration conflict; preserve local state and inspect manually"
        );
    };
    let original = snapshot();
    blocked_edit("apply", CLIENTS[1], id);
    let status = daily_park::invoke_park_json(&h.home, &["--json", "daily", "status"], None, 3);
    assert!(
        status["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("other_active_credential"))
    );
    assert!(snapshot() == original);
    h.admin_run(&["identity", "remove-grant", principal, &h.project_id]);
    h.admin_run(&["identity", "revoke-credential", id]);
    daily(&h, &["reissue", "--confirm"], 0);
    daily(&h, &["add", "--client", CLIENTS[1], "--confirm"], 0);
    let shared = snapshot();
    for (kind, entry) in CLIENTS.into_iter().zip(installed(&h)) {
        for action in ["apply", "remove"] {
            blocked_edit(action, kind, entry.selector());
            assert!(snapshot() == shared);
        }
    }
    daily(&h, &["status"], 0);
    cleanup(&mut h);
}

fn driver(h: &SyntheticParkHarness, expected: &Value, action: &str) -> Value {
    e3b_driver(
        &h.home,
        &h.w,
        json!({
            "mode":"shared","action":action,"exe":bin_path(),"d":h.d,"r":h.r,"p":h.project_id,
            "w":h.w,"client":CLIENTS[0],"dir":h.f,"rt":h.runtime_instance_dir(),
            "expected":expected,"reader":h.principal_id,"ws":h.workspace_id
        }),
    )
}

fn cleanup(h: &mut SyntheticParkHarness) {
    assert_eq!(driver(h, &Value::Null, "cleanup")["cleanup"], true);
    h.stop_cleanly_for_teardown();
    assert_eq!(
        fs::read_dir(h.d.join("agent-credentials")).unwrap().count(),
        0
    );
}

fn record(h: &SyntheticParkHarness) -> Value {
    let v: Value =
        serde_json::from_slice(&fs::read(h.d.join("workspace-config-v1.json")).unwrap()).unwrap();
    assert_eq!(v["version"], 2);
    assert_eq!(v["members"].as_array().unwrap().len(), 2);
    for (i, kind) in CLIENTS.iter().enumerate() {
        assert_eq!(v["members"][i]["client"], *kind);
    }
    v
}

fn file(path: &Path) -> (String, Vec<u8>) {
    (managed_key(path, false).unwrap(), fs::read(path).unwrap())
}

#[derive(PartialEq)]
struct Installed {
    member: Value,
    slot: (String, Vec<u8>),
    files: Vec<(PathBuf, String, Vec<u8>)>,
}

impl Installed {
    fn selector(&self) -> &str {
        self.member["selector"].as_str().unwrap()
    }

    fn issuance(&self, h: &SyntheticParkHarness, index: usize) -> Value {
        let v = h.admin_run(&["identity", "agent-issuance-status", self.selector()]);
        assert_eq!(v["principal_id"], self.member["principal_id"]);
        assert_eq!(v["credential_id"], self.selector());
        assert_eq!(
            v["expires_at_ms"].as_i64().unwrap() - v["issued_at_ms"].as_i64().unwrap(),
            TTL_MS[index]
        );
        v
    }
}

fn installed(h: &SyntheticParkHarness) -> [Installed; 2] {
    let slots = h.d.join("agent-credentials");
    assert_eq!(fs::read_dir(&slots).unwrap().count(), 2);
    let receipt = record(h);
    let result = std::array::from_fn(|i| {
        let member = receipt["members"][i].clone();
        let selector = member["selector"].as_str().unwrap();
        let slot = file(&slots.join(format!("{selector}.token")));
        assert_eq!(member["slot_key"], slot.0);
        let files = dir_snapshot(&h.w.join([".codex", PLUGIN][i]));
        assert!(
            files
                .iter()
                .any(|(_, _, data)| String::from_utf8_lossy(data).contains(selector))
        );
        Installed {
            member,
            slot,
            files,
        }
    });
    assert_ne!(result[0].selector(), result[1].selector());
    result
}

fn check_change(h: &SyntheticParkHarness, before: &[Installed; 2], i: usize) -> [Installed; 2] {
    let after = installed(h);
    assert!(after[1 - i] == before[1 - i], "other installation changed");
    assert_ne!(after[i].selector(), before[i].selector());
    assert_eq!(
        after[i].member["principal_id"],
        before[i].member["principal_id"]
    );
    assert!(
        !h.d.join("agent-credentials")
            .join(format!("{}.token", before[i].selector()))
            .exists()
    );
    assert!(before[i].issuance(h, i)["revoked_at_ms"].is_number());
    assert!(after[i].issuance(h, i)["revoked_at_ms"].is_null());
    assert!(!h.f.join("reissue-pending-v1.json").exists());
    after
}

fn rotate(h: &SyntheticParkHarness, before: &[Installed; 2], i: usize) -> [Installed; 2] {
    let v = daily(h, &["reissue", "--client", CLIENTS[i], "--confirm"], 0);
    assert_eq!(v["result"], "reissued");
    assert_eq!(v["client"], CLIENTS[i]);
    assert_eq!(v["approved_ttl_seconds"], TTL_MS[i] / 1000);
    let after = check_change(h, before, i);
    for entry in before.iter().chain(&after) {
        assert!(!v.to_string().contains(entry.selector()));
    }
    after
}

#[test]
#[ignore = "local E.3d acceptance with 33 rotations per reader and Node 24"]
fn alternating_reissues_cross_history_limit_for_both_readers() {
    let (mut h, expected) = pair();
    let baseline = driver(&h, &expected, "read");
    let mut current = installed(&h);
    let grants = || {
        CLIENTS.map(|client| {
            let r = record(&h);
            let member = r["members"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["client"] == client)
                .unwrap();
            let grant = h.admin_run(&[
                "identity",
                "project-write-protection-status",
                &h.project_id,
                "--principal-id",
                member["principal_id"].as_str().unwrap(),
            ])["grant"]
                .clone();
            assert!(grant["auth_version"].is_number());
            grant
        })
    };
    let original = grants();
    let profile = file(&h.profile);
    let exclude = file(&h.w.join(".git/info/exclude"));
    for round in 1..=66 {
        current = rotate(&h, &current, (round - 1) % 2);
        assert!(file(&h.profile) == profile && file(&h.w.join(".git/info/exclude")) == exclude);
        if matches!(round, 1 | 33 | 65 | 66) {
            assert_eq!(grants(), original);
            assert_eq!(daily(&h, &["status"], 0)["result"], "observed");
            assert_eq!(driver(&h, &expected, "read"), baseline);
        }
    }
    cleanup(&mut h);
}

fn partial(report: &Value, authorization: &str, delivery: &str) {
    assert_eq!(report["service"], "running");
    assert_eq!(report["result"], "attention");
    assert_eq!(report["reason"], "partial");
    let members = report["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0]["client"], CLIENTS[0]);
    assert_eq!(members[0]["authorization"], "active");
    assert_eq!(members[0]["delivery"], "matched");
    assert_eq!(members[0]["next"], "use");
    assert_eq!(members[1]["client"], CLIENTS[1]);
    assert_eq!(members[1]["authorization"], authorization);
    assert_eq!(members[1]["delivery"], delivery);
    assert_eq!(
        members[1]["next"],
        if authorization == "expired" {
            "reissue"
        } else {
            "inspect"
        }
    );
    if report["action"] == "resume" {
        assert_eq!(report["activated"], true);
        assert_eq!(report["next"], "status");
    }
}

fn park(h: &mut SyntheticParkHarness) {
    let pid = h.read_live_endpoint().unwrap().pid;
    assert_eq!(daily(h, &["park", "--confirm"], 0)["service"], "parked");
    h.stop_cleanly_for_teardown();
    assert!(!daily_park::is_exact_pid_running(pid));
    offline(h);
}

fn offline(h: &SyntheticParkHarness) {
    assert!(h.daemon.0.is_none());
    assert!(!h.runtime_instance_dir().join("endpoint.json").exists());
    assert!(h.handoff.is_file());
    let shutdown: Value =
        serde_json::from_slice(&fs::read(h.runtime_instance_dir().join("shutdown.json")).unwrap())
            .unwrap();
    assert_eq!(shutdown["failures"], json!([]));
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!h.d.join(format!("mnemosyne.db{suffix}")).exists());
    }
}

// Work only on the two selected synthetic credentials under the stopped fixture lock.
// No wall-clock sleeps or changes to the accepted clock, bindings or grant versions.
fn expire_pair(h: &SyntheticParkHarness, readers: &[Installed; 2]) {
    offline(h);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(h.d.join("daemon.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let mut cmd = Command::new("node");
    isolate_env(&mut cmd, &h.home);
    let out = cmd.args(["--no-warnings", "-e", r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(process.argv[1]);
try {
    db.exec('BEGIN IMMEDIATE');
    const shift = db.prepare("UPDATE identity_agent_credentials SET issued_at_ms=issued_at_ms-?, expires_at_ms=expires_at_ms-? WHERE credential_id=? AND revoked_at_ms IS NULL AND credential_kind='scoped_reader' AND expires_at_ms-issued_at_ms=?");
    for (const [index, ttl] of [600000,86400000].entries()) {
        if (shift.run(ttl+60000,ttl+60000,process.argv[index+2],ttl).changes !== 1) throw Error('unexpected fixture');
    }
    db.exec('COMMIT; PRAGMA wal_checkpoint(TRUNCATE)');
} finally { db.close(); }
"#]).arg(h.d.join("mnemosyne.db")).arg(readers[0].selector()).arg(readers[1].selector()).output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    offline(h);
}

// Read using the healthy installed command even while the two-bridge driver cannot
// initialize both ends. The project and checkpoint must come from the bridge.
async fn healthy_reader(h: &SyntheticParkHarness, expected: &Value) {
    let text = fs::read_to_string(h.w.join(".codex/config.toml")).unwrap();
    let get = |prefix: &str| text.lines().find_map(|l| l.strip_prefix(prefix)).unwrap();
    let exe: PathBuf = serde_json::from_str(get("command = ")).unwrap();
    assert_eq!(
        fs::canonicalize(&exe).unwrap(),
        fs::canonicalize(bin_path()).unwrap()
    );
    let args: Vec<String> = serde_json::from_str(get("args = ")).unwrap();
    let mut cmd = Command::new(exe);
    isolate_env(&mut cmd, &h.home);
    let mut child = TokioCommand::from(cmd)
        .args(args)
        .current_dir(&h.w)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut project = Value::Null;
    for id in 1..=3 {
        let (method, params) = match id {
            1 => (
                "initialize",
                json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"healthy-reader","version":"1"}}),
            ),
            2 => ("tools/call", json!({"name":"project_list","arguments":{}})),
            _ => (
                "tools/call",
                json!({"name":"project_context","arguments":{"project_id":project}}),
            ),
        };
        let packet = json!({"id":id, "method":method, "jsonrpc":"2.0","params":params});
        input
            .write_all(format!("{packet}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(7), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], id);
        assert!(answer.get("error").is_none());
        if id == 1 {
            assert_eq!(answer["result"]["protocolVersion"], "2025-11-25");
            continue;
        }
        let body: Value =
            serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        if id == 2 {
            assert_eq!(body["items"].as_array().unwrap().len(), 1);
            project = body["items"][0]["project_id"].clone();
            assert_eq!(project, h.project_id);
        } else {
            assert_eq!(body["principal_id"], h.principal_id);
            assert_eq!(body["scope"], "read");
            assert_eq!(body["latest_checkpoint"]["memory_id"], expected["k"]);
        }
    }
    drop(input);
    assert!(
        tokio::time::timeout(Duration::from_secs(7), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn all_expired_preserves_handoff_then_recovers_one_at_a_time() {
    let (mut h, expected) = pair();
    let baseline = driver(&h, &expected, "read");
    let original = installed(&h);
    let admin = h.runtime_instance_dir().join("auth.token");
    let old_admin = file(&admin);
    park(&mut h);
    daily(&h, &["parked"], 0);
    expire_pair(&h, &original);

    let snapshot = || [&h.f, &h.r, &h.d, &h.w].map(|p| dir_snapshot(p));
    let before = snapshot();
    let denied = daily(&h, &["resume", "--confirm"], 3);
    assert_eq!(denied["reason"], "reader_expired");
    assert_eq!(denied["activated"], false);
    assert_eq!(denied["service"], "parked");
    assert_eq!(denied["next"], "resume_reissue");
    offline(&h);
    assert!(
        before == snapshot(),
        "ordinary resume changed stopped state"
    );

    let one = daily(
        &h,
        &["resume", "--reissue", "--client", CLIENTS[0], "--confirm"],
        3,
    );
    partial(&one, "expired", "matched");
    assert_eq!(one["client"], CLIENTS[0]);
    assert!(!h.handoff.exists() && !h.f.join("resume-pending-v1.json").exists());
    let next = h.read_live_endpoint().unwrap().instance_id.to_string();
    assert_ne!(next, h.instance);
    assert!(file(&admin).1 != old_admin.1);
    let current = check_change(&h, &original, 0);
    assert!(original[1].issuance(&h, 1)["revoked_at_ms"].is_null());
    partial(&daily(&h, &["status"], 3), "expired", "matched");
    healthy_reader(&h, &expected).await;

    rotate(&h, &current, 1);
    assert_eq!(daily(&h, &["status"], 0)["service"], "running");
    assert_eq!(
        h.read_live_endpoint().unwrap().instance_id.to_string(),
        next
    );
    assert_eq!(driver(&h, &expected, "read"), baseline);
    park(&mut h);
    // The rejected preflight and maintenance must not have booked extra boots.
    driver(&h, &json!({"instances":[h.instance,next]}), "audit");
    daily(&h, &["resume", "--confirm"], 0);
    assert_eq!(driver(&h, &expected, "read"), baseline);
    cleanup(&mut h);
}

#[tokio::test]
async fn plugin_drift_is_local_across_resume_and_does_not_revoke() {
    let (mut h, expected) = pair();
    let baseline = driver(&h, &expected, "read");
    let before = installed(&h);
    let receipt = file(&h.d.join("workspace-config-v1.json"));
    let plugin = h.w.join(PLUGIN);
    let manifest = plugin.join("plugin.json");
    let saved = h.w.join("original-plugin.json");
    fs::rename(&manifest, &saved).unwrap();
    partial(&daily(&h, &["status"], 3), "active", "drift");
    assert!(!manifest.exists());
    // A different file containing exactly the old bytes is still a conflict.
    fs::copy(&saved, &manifest).unwrap();
    assert!(fs::read(&manifest).unwrap() == fs::read(&saved).unwrap());
    assert_ne!(
        managed_key(&manifest, false).unwrap(),
        managed_key(&saved, false).unwrap()
    );
    let drifted = dir_snapshot(&h.w);
    let rejected = |h: &SyntheticParkHarness| {
        let config: Value =
            serde_json::from_slice(&fs::read(plugin.join("mcp_config.json")).unwrap()).unwrap();
        let binding = &config["mcpServers"]["mem-r"];
        let exe = Path::new(binding["command"].as_str().unwrap());
        assert_eq!(
            fs::canonicalize(exe).unwrap(),
            fs::canonicalize(bin_path()).unwrap()
        );
        let mut cmd = Command::new(exe);
        isolate_env(&mut cmd, &h.home);
        let out = cmd
            .args(
                binding["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap()),
            )
            .current_dir(&h.w)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("cannot verify managed delivery"));
    };
    partial(&daily(&h, &["status"], 3), "active", "drift");
    assert_eq!(
        daily(&h, &["reissue", "--client", CLIENTS[1], "--confirm"], 3)["reason"],
        "delivery_changed"
    );
    rejected(&h);
    healthy_reader(&h, &expected).await;
    park(&mut h);
    assert_eq!(daily(&h, &["parked"], 3)["reason"], "partial");
    partial(&daily(&h, &["resume", "--confirm"], 3), "active", "drift");
    assert_ne!(
        h.read_live_endpoint().unwrap().instance_id.to_string(),
        h.instance
    );
    partial(&daily(&h, &["status"], 3), "active", "drift");
    rejected(&h);
    healthy_reader(&h, &expected).await;
    assert!(dir_snapshot(&h.w) == drifted);
    assert!(receipt == file(&h.d.join("workspace-config-v1.json")));
    let current = installed(&h);
    assert!(current[0] == before[0] && current[1].slot == before[1].slot);
    assert!(current[1].issuance(&h, 1)["revoked_at_ms"].is_null());

    // Only the fixture operator restores the original object.
    fs::remove_file(&manifest).unwrap();
    fs::rename(&saved, &manifest).unwrap();
    assert!(installed(&h) == before);
    daily(&h, &["status"], 0);

    // The right bytes under a different slot object must also fail locally.
    let slot =
        h.d.join("agent-credentials")
            .join(format!("{}.token", before[1].selector()));
    let saved = h._temp.0.join("saved-synthetic-slot");
    fs::rename(&slot, &saved).unwrap();
    write_private_file_atomic(&slot, &before[1].slot.1).unwrap();
    let replaced = file(&slot);
    assert_ne!(replaced.0, before[1].slot.0);
    partial(&daily(&h, &["status"], 3), "active", "drift");
    rejected(&h);
    healthy_reader(&h, &expected).await;
    assert!(file(&slot) == replaced);
    fs::remove_file(&slot).unwrap();
    fs::rename(&saved, &slot).unwrap();
    assert!(installed(&h) == before);
    daily(&h, &["status"], 0);
    assert_eq!(driver(&h, &expected, "read"), baseline);
    cleanup(&mut h);
}

const RECONCILE: &[&str] = &["reconcile", "--confirm"];
const DELIVERY: &str = "delivery-pending-v1.json";
const REISSUE: &str = "reissue-pending-v1.json";
const RECEIPT: &str = "workspace-config-v1.json";

fn pending_change(h: &SyntheticParkHarness, args: &[&str], reason: &str, kind: &str) -> Value {
    let report = daily_report(h, args, 3);
    assert_eq!(report["version"], 2);
    assert_eq!(report["pending"], true);
    assert_eq!(report["next"], "reconcile");
    assert_eq!(report["reason"], reason);
    assert_eq!(report["activated"], false);
    if kind == "remove" {
        assert_eq!(report["db_revoked"], true);
        assert_eq!(report["files_cleaned"], false);
    }
    let (name, other) = if kind == "reissue" {
        (REISSUE, DELIVERY)
    } else {
        (DELIVERY, REISSUE)
    };
    let p: Value = serde_json::from_slice(&fs::read(h.f.join(name)).unwrap()).unwrap();
    assert_eq!(p["version"], 2);
    assert_eq!(p["kind"], kind);
    assert_eq!(p["client"], CLIENTS[1]);
    if kind != "convert" {
        assert_eq!(p["change"]["operation_id"], p["operation_id"]);
        assert_eq!(p["change"]["principal_id"], p["principal"]);
        assert_eq!(p["change"]["confirm"], true);
        assert!(p["plan"]["staged"].is_object());
    }
    assert!(!h.f.join(other).exists() && !h.f.join("resume-pending-v1.json").exists());
    p
}

fn issued(h: &SyntheticParkHarness, principal: &str) -> Value {
    let v = h.admin_run(&["identity", "list-agent-credentials", principal]);
    assert_eq!(v["next_after_credential_id"], Value::Null);
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["principal_id"] == principal)
    );
    v
}

fn no_more_work(h: &SyntheticParkHarness) {
    assert!(!h.f.join(DELIVERY).exists() && !h.f.join(REISSUE).exists());
    let snapshot = || {
        (
            dir_snapshot(&h.f),
            dir_snapshot(&h.w),
            dir_snapshot(&h.d.join("agent-credentials")),
            file(&h.d.join(RECEIPT)),
            dir_snapshot(&h.r),
        )
    };
    let done = snapshot();
    let again = daily(h, RECONCILE, 0);
    assert_eq!(again["result"], "unchanged");
    assert_eq!(again["reason"], "no_pending");
    assert_eq!(again["activated"], false);
    assert!(snapshot() == done);
}

#[tokio::test]
async fn interrupted_remove_keeps_conflict_and_recovers_only_the_revoked_member() {
    let (mut h, expected) = pair();
    let original = installed(&h);
    let target = &original[1];
    let plugin = h.w.join(PLUGIN);
    let manifest = plugin.join("plugin.json");
    let receipt = file(&h.d.join(RECEIPT));
    let profile = file(&h.profile);
    let auth = file(&h.runtime_instance_dir().join("auth.token"));
    fs::write(&manifest, b"operator-owned change").unwrap();
    let conflict = dir_snapshot(&plugin);
    let p = pending_change(
        &h,
        &["remove", "--client", CLIENTS[1], "--confirm"],
        "delivery_changed",
        "remove",
    );
    assert_eq!(p["change"]["old_credential_id"], target.selector());
    assert!(target.issuance(&h, 1)["revoked_at_ms"].is_number());
    let principal = p["principal"].as_str().unwrap();
    let revoked = issued(&h, principal);
    let status = h.admin_run(&[
        "identity",
        "project-write-protection-status",
        &h.project_id,
        "--principal-id",
        principal,
    ]);
    assert!(status["grant"].is_null());
    healthy_reader(&h, &expected).await;
    assert!(dir_snapshot(&plugin) == conflict);
    // The very same blocked operation cannot adopt the conflict or spuriously succeed.
    let retry = pending_change(&h, RECONCILE, "delivery_changed", "remove");
    assert_eq!(retry["operation_id"], p["operation_id"]);
    assert!(dir_snapshot(&plugin) == conflict);
    assert!(file(&h.d.join(RECEIPT)) == receipt && file(&h.profile) == profile);

    // Keep the entire displaced plugin intact, including the unrecognized manifest.
    let preserved = h.w.join("operator-saved-plugin");
    fs::rename(&plugin, &preserved).unwrap();
    let saved = dir_snapshot(&preserved);
    let report = daily(&h, RECONCILE, 0);
    assert_eq!(report["result"], "removed");
    assert_eq!(report["db_revoked"], true);
    assert_eq!(report["files_cleaned"], true);
    no_more_work(&h);
    assert!(dir_snapshot(&preserved) == saved);
    assert!(fs::read(preserved.join("plugin.json")).unwrap() == b"operator-owned change");
    assert!(!plugin.exists());
    assert_eq!(issued(&h, principal), revoked);
    let slots = h.d.join("agent-credentials");
    assert_eq!(fs::read_dir(&slots).unwrap().count(), 1);
    assert!(file(&slots.join(format!("{}.token", original[0].selector()))) == original[0].slot);
    assert!(dir_snapshot(&h.w.join(".codex")) == original[0].files);
    assert!(file(&h.runtime_instance_dir().join("auth.token")) == auth);
    assert_eq!(
        h.read_live_endpoint().unwrap().instance_id.to_string(),
        h.instance
    );
    driver(&h, &expected, "single");
    h.admin_run(&["identity", "remove-grant", &h.principal_id, &h.project_id]);
    h.admin_run(&["identity", "revoke-credential", original[0].selector()]);
    h.stop_cleanly_for_teardown();
    assert_eq!(fs::read_dir(slots).unwrap().count(), 0);
}

// Deny delete sharing on exactly one existing fixture object. Ordinary opens
// and reads remain valid. No process timing or production failpoint is needed.
#[cfg(windows)]
fn prevent_replace(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const READ_WRITE: u32 = 0x1 | 0x2;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(READ_WRITE)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[tokio::test]
async fn interrupted_conversion_and_add_reconcile_only_the_committed_pair() {
    let mut expected = Value::Null;
    let mut h = SyntheticParkHarness::build(CLIENTS[0], Some(&mut expected));
    daily(&h, &["reissue", "--confirm"], 0);
    let first = issued(&h, &h.principal_id);
    let slots = h.d.join("agent-credentials");
    let original = dir_snapshot(&slots);
    let receipt = h.d.join(RECEIPT);
    let old = file(&receipt);
    let legacy = file(&h.profile);
    let add = &["add", "--client", CLIENTS[1], "--confirm"];
    let hold = prevent_replace(&receipt);
    pending_change(&h, add, "delivery_changed", "convert");
    drop(hold);
    assert!(file(&receipt) == old && file(&h.profile) == legacy);
    let converted = daily(&h, RECONCILE, 0);
    assert_eq!(converted["result"], "unchanged");
    no_more_work(&h);
    assert!(dir_snapshot(&slots) == original);
    assert_eq!(issued(&h, &h.principal_id), first);
    driver(&h, &expected, "single");

    // A second explicit add is required after finishing the conversion.
    let old = file(&receipt);
    let hold = prevent_replace(&receipt);
    let p = pending_change(&h, add, "delivery_changed", "add");
    drop(hold);
    assert!(file(&receipt) == old);
    assert_eq!(p["instance"], h.instance);
    let principal = p["principal"].as_str().unwrap();
    let committed = issued(&h, principal);
    let rows = committed["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let old_id = &p["change"]["old_credential_id"];
    let new_id = &p["change"]["new_credential_id"];
    assert!(
        rows.iter()
            .any(|r| r["credential_id"] == *old_id && r["revoked_at_ms"].is_number())
    );
    assert!(
        rows.iter()
            .any(|r| r["credential_id"] == *new_id && r["revoked_at_ms"].is_null())
    );
    healthy_reader(&h, &expected).await;
    // Reconstruct the prefix immediately before publishing the manifest by
    // returning that same object to its staged name. The config is already live.
    let plugin = h.w.join(PLUGIN);
    let manifest = plugin.join("plugin.json");
    let staged =
        h.w.join(".git")
            .join(format!(
                "mnemosyne-delivery-{}",
                p["plan"]["operation_id"].as_str().unwrap()
            ))
            .join("1");
    let ready = dir_snapshot(&plugin);
    fs::rename(&manifest, &staged).unwrap();
    assert!(plugin.join("mcp_config.json").is_file());
    assert_eq!(
        managed_key(&staged, false).unwrap(),
        p["plan"]["staged"]["new"]["receipt"]["files"][1][0]
    );
    let hold = prevent_replace(&receipt);
    let again = pending_change(&h, RECONCILE, "delivery_changed", "add");
    drop(hold);
    assert_eq!(again["operation_id"], p["operation_id"]);
    assert!(dir_snapshot(&plugin) == ready && !staged.exists());
    let report = daily(&h, RECONCILE, 0);
    assert_eq!(report["result"], "added");
    no_more_work(&h);
    assert_eq!(issued(&h, principal), committed);
    assert_eq!(issued(&h, &h.principal_id), first);
    assert_eq!(installed(&h)[1].selector(), new_id.as_str().unwrap());
    assert!(dir_snapshot(&plugin) == ready);
    assert_eq!(
        h.read_live_endpoint().unwrap().instance_id.to_string(),
        h.instance
    );
    driver(&h, &expected, "read");
    cleanup(&mut h);
}

#[cfg(windows)]
#[tokio::test]
async fn online_and_offline_reissue_recover_after_old_slot_cleanup_failure() {
    let (mut h, expected) = pair();
    let baseline = driver(&h, &expected, "read");
    let mut before = installed(&h);
    let original_instance = h.instance.clone();
    let auth = file(&h.runtime_instance_dir().join("auth.token"));
    for parked in [false, true] {
        let target = &before[1];
        let principal = target.member["principal_id"].as_str().unwrap();
        let previous = issued(&h, principal);
        let args: &[&str] = if parked {
            park(&mut h);
            &["resume", "--reissue", "--client", CLIENTS[1], "--confirm"]
        } else {
            &["reissue", "--client", CLIENTS[1], "--confirm"]
        };
        let diag = parked.then(|| file(&h.d.join("daemon.lock")));
        let old_handoff = parked.then(|| file(&h.handoff));
        let slot =
            h.d.join("agent-credentials")
                .join(format!("{}.token", target.selector()));
        let hold = prevent_replace(&slot);
        let p = pending_change(&h, args, "old_slot_cleanup_failed", "reissue");
        drop(hold);
        assert!(file(&slot) == target.slot);
        assert_eq!(p["change"]["old_credential_id"], target.selector());
        let new_id = p["change"]["new_credential_id"].as_str().unwrap();
        assert_eq!(record(&h)["members"][1]["selector"], new_id);
        let installed_config = dir_snapshot(&h.w.join(PLUGIN));
        let receipt = file(&h.d.join(RECEIPT));
        if parked {
            offline(&h);
            assert!(old_handoff.as_ref() == Some(&file(&h.handoff)));
        } else {
            assert!(target.issuance(&h, 1)["revoked_at_ms"].is_number());
            healthy_reader(&h, &expected).await;
            conflicting_intents(&h, &p);
        }
        let report = daily(&h, RECONCILE, 0);
        assert_eq!(report["result"], "reissued");
        assert_eq!(report["service"], if parked { "parked" } else { "running" });
        assert!(!slot.exists());
        assert!(
            dir_snapshot(&h.w.join(PLUGIN)) == installed_config
                && file(&h.d.join(RECEIPT)) == receipt
        );
        no_more_work(&h);
        assert!(file(&h.runtime_instance_dir().join("auth.token")) == auth);
        if parked {
            offline(&h);
            assert!(old_handoff.as_ref() != Some(&file(&h.handoff)));
            assert!(diag.as_ref() == Some(&file(&h.d.join("daemon.lock"))));
            driver(&h, &json!({"instances":[original_instance]}), "audit");
            daily(&h, &["resume", "--confirm"], 0);
            assert_ne!(
                h.read_live_endpoint().unwrap().instance_id.to_string(),
                original_instance
            );
        } else {
            assert_eq!(
                h.read_live_endpoint().unwrap().instance_id.to_string(),
                original_instance
            );
        }
        let now = issued(&h, principal);
        assert_eq!(
            now["items"].as_array().unwrap().len(),
            previous["items"].as_array().unwrap().len() + 1
        );
        before = check_change(&h, &before, 1);
        assert_eq!(before[1].selector(), new_id);
        assert_eq!(driver(&h, &expected, "read"), baseline);
    }
    cleanup(&mut h);
}

#[cfg(windows)]
fn conflicting_intents(h: &SyntheticParkHarness, p: &Value) {
    let path = h.f.join(REISSUE);
    let raw = fs::read_to_string(&path).unwrap();
    let snapshot = || {
        (
            dir_snapshot(&h.f),
            dir_snapshot(&h.w),
            dir_snapshot(&h.d.join("agent-credentials")),
            file(&h.d.join(RECEIPT)),
        )
    };
    let second = h.f.join(DELIVERY);
    write_private_file_atomic(&second, raw.as_bytes()).unwrap();
    let duplicate = snapshot();
    assert_eq!(daily_report(h, RECONCILE, 1)["reason"], "record_invalid");
    assert!(snapshot() == duplicate);
    fs::remove_file(second).unwrap();

    // Change only the envelope operation, preserving the exact nested request.
    let wrong = raw.replacen(
        p["operation_id"].as_str().unwrap(),
        &Uuid::new_v4().to_string(),
        1,
    );
    assert!(raw != wrong);
    fs::write(&path, wrong).unwrap();
    let mismatch = snapshot();
    assert_eq!(daily_report(h, RECONCILE, 3)["reason"], "binding_changed");
    assert!(snapshot() == mismatch);
    fs::write(path, raw).unwrap();
}
