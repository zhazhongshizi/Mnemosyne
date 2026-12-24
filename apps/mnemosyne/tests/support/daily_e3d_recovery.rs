//! Interrupted v2 operations at the real CLI boundary. All paths and identities
//! belong to SyntheticParkHarness. No fault injection option in production.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::time::Instant;

const RECONCILE: &[&str] = &["reconcile", "--confirm"];

fn key(path: &Path) -> String {
    managed_key(path, false).unwrap()
}
fn digest(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

#[test]
fn convert_rejects_mismatched_plan_without_writes_and_retires_after_expiry() {
    let mut h = SyntheticParkHarness::build_with_ttl("codex", 15, None);
    daily(&h, &["reissue", "--confirm"], 0);
    let slots = h.d.join("agent-credentials");
    let slot = fs::read_dir(&slots)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let id = slot.file_stem().unwrap().to_str().unwrap();
    let slot_key = key(&slot);
    let record = h.d.join("workspace-config-v1.json");
    let receipt_key = key(&record);
    let receipt_hash = digest(&fs::read(&record).unwrap());
    let role = fs::read_dir(&h.d)
        .unwrap()
        .map(|v| v.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("workspace-role-")
        })
        .unwrap();
    let delivery_hash = digest(
        &serde_json::to_vec(&[
            receipt_key.clone(),
            receipt_hash.clone(),
            key(&role),
            digest(&fs::read(role).unwrap()),
        ])
        .unwrap(),
    );
    let lock = key(&h.d.join("workspace-config.lock"));
    let profile = key(&h.profile);
    let profile_hash = digest(&fs::read(&h.profile).unwrap());
    let db = key(&h.d.join("mnemosyne.db"));
    let auth = key(&h.runtime_instance_dir().join("auth.token"));
    let endpoint = key(&h.runtime_instance_dir().join("endpoint.json"));
    let session = &h.instance;
    let principal = &h.principal_id;
    let operation = Uuid::new_v4();
    let stage = Uuid::new_v4();
    let plan = format!(
        r#"{{"change":"convert","client":"codex","principal_id":"{principal}","selector":"{id}","operation_id":"{stage}","before":["{receipt_key}","{receipt_hash}"],"lock_key":"{lock}","staged":null}}"#
    );
    let intent = |plan: &str| {
        format!(
            r#"{{"version":2,"kind":"convert","operation_id":"{operation}","instance":"{session}","client":"antigravity","principal":null,"objects":{{"profile_key":"{profile}","profile_sha256":"{profile_hash}","config_lock_key":"{lock}","database_key":"{db}","auth_key":"{auth}"}},"endpoint_key":"{endpoint}","parked":null,"members":[{{"client":"codex","principal_id":"{principal}"}}],"before":{{"receipt_key":"{receipt_key}","receipt_sha256":"{receipt_hash}","members":[{{"client":"codex","principal_id":"{principal}","selector":"{id}","slot_key":"{slot_key}","digest":"{delivery_hash}","matched":true}}]}},"change":null,"approved_ttl_seconds":null,"plan":{plan},"new_slot_key":null,"predecessor_slot_key":null,"next_profile_sha256":null,"next_handoff_sha256":null}}"#
        )
    };
    let pending = h.f.join("delivery-pending-v1.json");
    let before_slots = dir_snapshot(&slots);
    for bad in [
        plan.replace("convert", "remove"),
        plan.replace("codex", "antigravity"),
        plan.replace(id, &Uuid::new_v4().to_string()),
        plan.replace(principal, &Uuid::new_v4().to_string()),
        plan.replace(&receipt_hash, &"0".repeat(64)),
        plan.replace(&receipt_key, &profile),
    ] {
        write_private_file_atomic(&pending, intent(&bad).as_bytes()).unwrap();
        let snapshot = || [dir_snapshot(&h.f), dir_snapshot(&slots), dir_snapshot(&h.w)];
        let before = snapshot();
        daily(&h, RECONCILE, 3);
        assert!(before == snapshot());
        assert_eq!(key(&record), receipt_key);
        assert_eq!(digest(&fs::read(&record).unwrap()), receipt_hash);
    }
    write_private_file_atomic(&pending, intent(&plan).as_bytes()).unwrap();
    thread::sleep(Duration::from_millis(15_250));
    let result = daily(&h, RECONCILE, 3);
    assert_eq!(result["reason"], "reader_expired");
    assert_eq!(result["next"], "reissue");
    assert_eq!(result["pending"], false);
    assert!(!pending.exists() && !h.w.join(".agents").exists());
    assert!(dir_snapshot(&slots) == before_slots);
    let receipt: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(receipt["members"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["members"][0]["selector"], id);
    assert_eq!(daily(&h, RECONCILE, 0)["reason"], "no_pending");
    let status = daily(&h, &["status"], 3);
    assert_eq!(status["members"][0]["authorization"], "expired");
    assert_eq!(status["members"].as_array().unwrap().len(), 1);
    daily(&h, &["reissue", "--confirm"], 0);
    daily(&h, &["status"], 0);
    h.stop_cleanly_for_teardown();
    // Audit a stopped, byte-identical fixture copy only. Even after the
    // explicit reissue there must have been no attempt to enroll a peer.
    let database = h.d.join("mnemosyne.db");
    let copy = h.home.join("conversion-audit.db");
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!h.d.join(format!("mnemosyne.db{suffix}")).exists());
    }
    fs::copy(&database, &copy).unwrap();
    assert!(fs::read(&database).unwrap() == fs::read(&copy).unwrap());
    let mut audit = Command::new("node");
    isolate_env(&mut audit, &h.home);
    let out = audit.args(["--no-warnings","-e", r#"
const {DatabaseSync} = require('node:sqlite');
const db = new DatabaseSync(process.argv[1], {readOnly:true});
try {
  const grants = db.prepare('SELECT principal_id,project_id,scope FROM identity_project_grants').all();
  const agents = db.prepare('SELECT principal_id FROM identity_agents').all();
  if (grants.length !== 1 || grants[0].principal_id !== process.argv[2] ||
      grants[0].project_id !== process.argv[3] || grants[0].scope !== 'read' ||
      agents.length !== 1 || agents[0].principal_id !== process.argv[2]) process.exitCode = 1;
} finally { db.close(); }
"#]).arg(copy).arg(&h.principal_id).arg(&h.project_id).output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
}

fn receive(mut reader: std::process::ChildStdout) -> (std::process::ChildStdout, Value) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut header = [0; 4];
        reader.read_exact(&mut header).unwrap();
        let n = u32::from_be_bytes(header) as usize;
        assert!((1..=1024).contains(&n));
        let mut data = vec![0; n];
        reader.read_exact(&mut data).unwrap();
        let (version, frame): (u8, Value) = serde_json::from_slice(&data).unwrap();
        assert_eq!(version, 1);
        let _ = tx.send((reader, frame));
    });
    rx.recv_timeout(Duration::from_secs(16)).unwrap()
}

fn send(writer: &mut impl Write, body: String) {
    let data = format!("[1,{body}]");
    writer
        .write_all(&(data.len() as u32).to_be_bytes())
        .unwrap();
    writer.write_all(data.as_bytes()).unwrap();
    writer.flush().unwrap();
}

#[test]
fn lost_activate_ack_expired_reader_needs_a_live_original_witness() {
    let mut h = SyntheticParkHarness::build_with_ttl("codex", 48, None);
    enroll(&h, "codex");
    // remaining_ms is conservative and ends *before* the unambiguous expiry
    // boundary. Wait out the entire configured TTL from after enrollment.
    let expires = Instant::now() + Duration::from_secs(49);
    daily(&h, &["park", "--confirm"], 0);
    h.stop_cleanly_for_teardown();

    // Drive the same private channel as the parent, then deliberately close
    // the ACK pipe before ACTIVATE. Never use a public startup as a substitute.
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, &h.home);
    let mut child = StdChildGuard(Some(
        cmd.arg("__daily-resume-child")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    ));
    let c = child.0.as_mut().unwrap();
    let mut writer = c.stdin.take().unwrap();
    let (reader, hello) = receive(c.stdout.take().unwrap());
    let b = hello["Hello"]["b"].as_str().unwrap();
    let challenge = hello["Hello"]["challenge"].as_str().unwrap();
    let attempt = Uuid::new_v4();
    let previous = &h.instance;
    let raw = fs::read_to_string(&h.handoff).unwrap();
    let (objects, evidence) = raw
        .strip_prefix(r#"{"version":2,"objects":"#)
        .unwrap()
        .split_once(r#","shutdown_key":"#)
        .unwrap();
    let (_, evidence) = evidence.split_once(r#","delivery":"#).unwrap();
    let evidence = evidence.strip_suffix('}').unwrap();
    let original = fs::read_to_string(&h.profile).unwrap();
    let next = original.replacen(previous, b, 1);
    let pending = h.f.join("resume-pending-v1.json");
    let handoff_key = key(&h.handoff);
    let handoff_hash = digest(raw.as_bytes());
    let next_hash = digest(next.as_bytes());
    let data = format!(
        r#"{{"version":2,"attempt":"{attempt}","previous":"{previous}","candidate":"{b}","handoff_key":"{handoff_key}","handoff_sha256":"{handoff_hash}","original":{objects},"next_profile_sha256":"{next_hash}","evidence":{evidence},"selected":[]}}"#
    );
    write_private_file_atomic(&pending, data.as_bytes()).unwrap();
    let pk = key(&pending);
    let hash = digest(data.as_bytes());
    send(
        &mut writer,
        format!(
            r#"{{"SharedArm":{{"b":"{b}","challenge":"{challenge}","millis":14500,"attempt":"{attempt}","key":"{pk}","hash":"{hash}"}}}}"#
        ),
    );
    let (reader, prepared) = receive(reader);
    let selected = prepared["SharedPrepared"]["selectors"].as_array().unwrap();
    assert_eq!(selected.len(), 2);
    assert_eq!(prepared["SharedPrepared"]["b"], b);
    assert_eq!(prepared["SharedPrepared"]["attempt"], attempt.to_string());
    drop(reader);
    send(
        &mut writer,
        format!(r#"{{"Activate":{{"b":"{b}","attempt":"{attempt}"}}}}"#),
    );
    let end = Instant::now() + Duration::from_secs(7);
    loop {
        let mut probe = cli_command(
            &h.d,
            Some(&h.r),
            None,
            &["identity", "get-project", &h.project_id],
        );
        isolate_env(&mut probe, &h.home);
        if probe.output().unwrap().status.success() {
            break;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(80));
    }
    drop(writer);
    assert_eq!(h.read_live_endpoint().unwrap().pid, c.id());
    let sealed = fs::read_to_string(&pending).unwrap();
    let pair = serde_json::to_string(selected).unwrap();
    let one = serde_json::to_string(&selected[..1]).unwrap();
    assert!(sealed.ends_with(&format!("{pair}}}")));
    thread::sleep(expires.saturating_duration_since(Instant::now()));
    // With only the expired reader sealed in the attempt the healthy peer
    // cannot stand in for it. All recovery evidence must remain intact.
    write_private_file_atomic(&pending, sealed.replace(&pair, &one).as_bytes()).unwrap();
    let before = dir_snapshot(&h.f);
    let denied = daily(&h, RECONCILE, 3);
    assert_eq!(denied["reason"], "reader_not_ready");
    assert_eq!(denied["pending"], true);
    assert!(before == dir_snapshot(&h.f));

    write_private_file_atomic(&pending, sealed.as_bytes()).unwrap();
    let partial = daily(&h, RECONCILE, 3);
    assert_eq!(partial["reason"], "partial");
    assert_eq!(partial["service"], "running");
    assert_eq!(partial["activated"], true);
    assert_eq!(partial["pending"], false);
    assert_eq!(partial["members"][0]["authorization"], "expired");
    assert_eq!(partial["members"][1]["authorization"], "active");
    assert_eq!(fs::read_to_string(&h.profile).unwrap(), next);
    assert!(!pending.exists() && !h.handoff.exists());
    assert_eq!(daily(&h, RECONCILE, 0)["reason"], "no_pending");
    let pid = c.id();
    let ep = h.read_live_endpoint().unwrap();
    assert_eq!(ep.pid, pid);
    assert_eq!(ep.instance_id.to_string(), b);
    // We spawned this child directly. On Unix its PID remains visible until
    // the parent reaps it, even after the endpoint and lock have gone away.
    let mut stop = cli_command(&h.d, Some(&h.r), None, &["stop", "--expect-instance", b]);
    isolate_env(&mut stop, &h.home);
    assert!(stop.output().unwrap().status.success());
    assert!(await_daemon_exit(&mut child).unwrap().success());
    h.wait_stopped_and_lock_free(Some(pid), Duration::from_secs(10));
}
