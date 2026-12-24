use super::*;
use mnemosyne_platform::{
    ensure_private_dir, fs_sec::open_configuration_lock, loosen_permissions_for_testing,
    workspace::managed_key, write_private_file_atomic,
};
use std::io::Write as _;

#[cfg(windows)]
use super::daily::daily_base as park_daily_base;

const REMEMBER: &[&str] = &["--json", "daily", "remember", "--stdin", "--confirm"];
const PARK: &[&str] = &["--json", "daily", "park", "--confirm"];
const RESUME: &[&str] = &["--json", "daily", "resume", "--confirm"];
#[test]
fn daily_resume_two_generations() {
    for client in ["codex", "antigravity"] {
        let mut h = SyntheticParkHarness::new(client);
        let mut ids = vec![h.instance.clone()];
        let workspace = dir_snapshot(&h.w);
        let slots = dir_snapshot(&h.d.join("agent-credentials"));
        let database = managed_key(&h.d.join("mnemosyne.db"), false).unwrap();
        let auth = h.runtime_instance_dir().join("auth.token");
        let mut token = fs::read(&auth).unwrap();
        for _ in 0..2 {
            invoke_park_json(&h.home, PARK, None, 0);
            h.stop_cleanly_for_teardown();
            invoke_park_json(&h.home, PARKED, None, 0);
            let v = invoke_park_json(&h.home, RESUME, None, 0);
            assert_eq!(
                v,
                json!({"version":1,"action":"resume","result":"ready","reason":"verified","binding":"switched","next":"status"})
            );
            assert!(!h.handoff.exists() && !h.f.join("resume-pending-v1.json").exists());
            let t: Value = serde_json::from_slice(&fs::read(&h.profile).unwrap()).unwrap();
            let id = t["target"]["expected_instance"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(!ids.contains(&id));
            ids.push(id);
            let rotated = fs::read(&auth).unwrap();
            assert!(token != rotated);

            // Explicit file clients may ignore an env override. Send the old credential
            // directly to this fixture's pinned endpoint to verify rotation.
            let ep: EndpointMetadata = serde_json::from_slice(
                &fs::read(h.runtime_instance_dir().join("endpoint.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(ep.instance_id.to_string(), *ids.last().unwrap());
            assert_eq!(ep.credential_generation, 1);
            assert_eq!(status_with(&ep, &token), 401);
            assert!(
                workspace == dir_snapshot(&h.w)
                    && slots == dir_snapshot(&h.d.join("agent-credentials"))
            );
            assert_eq!(
                database,
                managed_key(&h.d.join("mnemosyne.db"), false).unwrap()
            );
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(reader_probe(&h));
            token = rotated;
            invoke_park_json(&h.home, &["--json", "daily", "status"], None, 0);
        }
        invoke_park_json(&h.home, PARK, None, 0);
        h.stop_cleanly_for_teardown();
    }
}
fn status_with(ep: &EndpointMetadata, secret: &[u8]) -> u16 {
    use std::io::BufRead;
    let mut socket =
        std::net::TcpStream::connect_timeout(&ep.http_addr, Duration::from_secs(2)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket,"GET /control/v1/status HTTP/1.1\r\nHost: {}\r\nx-mnemosyne-instance: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",ep.http_addr,ep.instance_id,std::str::from_utf8(secret).unwrap().trim()).unwrap();
    let mut line = String::new();
    std::io::BufReader::new(socket)
        .read_line(&mut line)
        .unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}
async fn reader_probe(h: &SyntheticParkHarness) {
    let mut cmd = cli_command(
        &h.d,
        Some(&h.r),
        None,
        &["mcp", "--agent-credential", &h.credential_id],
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
    for (id, method, params) in [
        (
            1,
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"resume-reader","version":"1"}}),
        ),
        (
            2,
            "tools/call",
            json!({"name":"project_context","arguments":{"project_id":h.project_id}}),
        ),
        (
            3,
            "tools/call",
            json!({"name":"project_check_write","arguments":{"project_id":h.project_id}}),
        ),
    ] {
        let msg = json!({"id":id,"jsonrpc":"2.0","method":method,"params":params});
        input
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        if id == 2 {
            let body: Value =
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(body["principal_id"], h.principal_id);
        } else if id == 3 {
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("FORBIDDEN")
            )
        }
    }
    drop(input);
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
}
#[test]
fn daily_resume_race_has_one_owner() {
    let mut h = SyntheticParkHarness::new("antigravity");
    invoke_park_json(&h.home, PARK, None, 0);
    h.stop_cleanly_for_teardown();
    let start = std::sync::Barrier::new(2);
    let run = || {
        start.wait();
        invoke_park_json(&h.home, RESUME, None, -1)
    };
    let (one, two) = thread::scope(|scope| {
        let second = scope.spawn(run);
        (run(), second.join().unwrap())
    });
    assert_eq!(
        [one, two].iter().filter(|r| r["result"] == "ready").count(),
        1
    );
    invoke_park_json(&h.home, &["--json", "daily", "status"], None, 0);
    invoke_park_json(&h.home, PARK, None, 0);
}
#[test]
fn daily_resume_preserves_blocked_and_pending_scenes() {
    let mut h = SyntheticParkHarness::new("codex");
    assert_eq!(
        invoke_park_json(&h.home, RESUME, None, 3)["reason"],
        "not_parked"
    );
    invoke_park_json(&h.home, PARK, None, 0);
    h.stop_cleanly_for_teardown();
    let l = h.d.join("daemon.lock");
    let diag = fs::read(&l).unwrap();
    let db = h.d.join("mnemosyne.db");
    let before = dir_snapshot(&h.f);
    for lock in [l.clone(), h.d.join("workspace-config.lock")] {
        let file = fs::File::open(lock).unwrap();
        file.try_lock().unwrap();
        assert_eq!(invoke_park_json(&h.home, RESUME, None, 3)["reason"], "busy");
    }
    for name in [
        "mnemosyne.db-wal",
        "mnemosyne.db-shm",
        "mnemosyne.db-journal",
        ".offline-recovery-witness-v1",
    ] {
        let side = h.d.join(name);
        fs::write(&side, b"synthetic").unwrap();
        invoke_park_json(&h.home, RESUME, None, 3);
        assert_eq!(fs::read(&side).unwrap(), b"synthetic");
        fs::remove_file(side).unwrap();
    }
    for file in [
        &h.handoff,
        &h.profile,
        &h.w.join(".codex/config.toml"),
        &h.w.join(".git/info/exclude"),
    ] {
        let bytes = fs::read(file).unwrap();
        fs::write(file, b"").unwrap();
        invoke_park_json(&h.home, RESUME, None, 3);
        fs::write(file, bytes).unwrap();
    }
    let ep = h.runtime_instance_dir().join("endpoint.json");
    write_private_file_atomic(&ep, b"synthetic").unwrap();
    invoke_park_json(&h.home, RESUME, None, 3);
    assert_eq!(fs::read(&ep).unwrap(), b"synthetic");
    fs::remove_file(ep).unwrap();
    let saved = h._temp.0.join("saved-db");
    fs::rename(&db, &saved).unwrap();
    invoke_park_json(&h.home, RESUME, None, 3);
    assert!(!db.exists());
    fs::copy(&saved, &db).unwrap();
    invoke_park_json(&h.home, RESUME, None, 3);
    fs::remove_file(&db).unwrap();
    fs::rename(saved, &db).unwrap();
    assert!(before == dir_snapshot(&h.f));
    assert_eq!(diag, fs::read(&l).unwrap());
    let slot =
        h.d.join("agent-credentials")
            .join(format!("{}.token", h.credential_id));
    let saved_slot = fs::read(&slot).unwrap();
    fs::write(&slot, b"unavailable").unwrap();
    // E.3c pre-promotion read-only precheck rejects a damaged reader slot BEFORE
    // promoting `daemon.lock`, discarding unpromoted pending and preserving `parked-v1.json`.
    let v = invoke_park_json(&h.home, RESUME, None, 3);
    assert_eq!(v["reason"], "reader_not_ready");
    assert!(before == dir_snapshot(&h.f));
    assert_eq!(diag, fs::read(&l).unwrap());
    assert!(!h.d.join("mnemosyne.db-wal").exists() && !h.d.join("mnemosyne.db-shm").exists());
    fs::write(&slot, saved_slot).unwrap();

    // Preserve the pending-scene blocking assertions using an explicit valid v1 pending record.
    let pending = h.f.join("resume-pending-v1.json");
    let raw_handoff = fs::read(&h.handoff).unwrap();
    let handoff_val: Value = serde_json::from_slice(&raw_handoff).unwrap();
    let original_profile = fs::read_to_string(&h.profile).unwrap();
    let cand = Uuid::new_v4().to_string();
    let next_profile = original_profile.replacen(&h.instance, &cand, 1);
    let sha_hex = |data: &[u8]| -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let mut s = String::with_capacity(64);
        for b in Sha256::digest(data) {
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };
    let pending_json = format!(
        "{{\"version\":1,\"attempt\":\"{}\",\"previous\":\"{}\",\"candidate\":\"{cand}\",\"profile_key\":\"{}\",\"profile_sha256\":\"{}\",\"next_profile_sha256\":\"{}\",\"handoff_key\":\"{}\",\"handoff_sha256\":\"{}\",\"database_key\":\"{}\",\"config_lock_key\":\"{}\",\"delivery_sha256\":\"{}\",\"old_auth_key\":\"{}\",\"agent_slot_key\":\"{}\"}}",
        Uuid::new_v4(),
        h.instance,
        managed_key(&h.profile, false).unwrap(),
        sha_hex(original_profile.as_bytes()),
        sha_hex(next_profile.as_bytes()),
        managed_key(&h.handoff, false).unwrap(),
        sha_hex(&raw_handoff),
        managed_key(&h.d.join("mnemosyne.db"), false).unwrap(),
        managed_key(&h.d.join("workspace-config.lock"), false).unwrap(),
        handoff_val["delivery_sha256"].as_str().unwrap(),
        managed_key(&h.runtime_instance_dir().join("auth.token"), false).unwrap(),
        managed_key(&slot, false).unwrap(),
    );
    write_private_file_atomic(&pending, pending_json.as_bytes()).unwrap();
    let bytes = fs::read_to_string(&pending).unwrap();
    assert!(
        bytes.len() <= 4096 && !bytes.contains(&h.credential_id) && !bytes.contains("SENTINEL")
    );
    let scene = dir_snapshot(&h.f);
    for op in [RESUME, PARK, PARKED] {
        assert_eq!(invoke_park_json(&h.home, op, None, 3)["reason"], "pending")
    }
    invoke_park_json(&h.home, &["--json", "daily", "status"], None, 1);
    assert!(scene == dir_snapshot(&h.f));
    let saved = h._temp.0.join("original-target");
    fs::rename(&h.profile, &saved).unwrap();
    let target: Value = serde_json::from_slice(&fs::read(&saved).unwrap()).unwrap();
    invoke_remember_json(&h.home, &serde_json::to_vec(&target["target"]).unwrap(), 1);
    assert!(!h.profile.exists());
    fs::rename(saved, &h.profile).unwrap();
    fs::write(&pending, b"{}").unwrap();
    let invalid = invoke_park_json(&h.home, &["--json", "daily", "status"], None, 1);
    assert_eq!(invalid["reasons"], json!(["resume_record_invalid"]));
    assert_eq!(fs::read(pending).unwrap(), b"{}");
}
// Drive only the two normal transitions of our own isolated child. Hold
// PREPARED for observation, then discard either the request or the final reply.
#[test]
fn daily_resume_pipe_loss_never_finishes_the_profile() {
    pipe_cases(&["prepared", "lost"]);
}
const RECONCILE: &[&str] = &["--json", "daily", "reconcile", "--confirm"];
#[test]
fn daily_reconcile_preserves_exited_candidate_at_each_commit_boundary() {
    pipe_cases(&["exited", "exited-switched", "exited-last"]);
}

#[test]
fn daily_reconcile_prefixes_and_competing_owners() {
    pipe_cases(&["switched", "last", "race", "offline", "stale", "revoked"]);
}
#[test]
#[ignore = "Windows synthetic Node 24 acceptance"]
fn daily_reconcile_content() {
    pipe_cases(&["online-content", "offline-content"]);
}
fn pipe_cases(cases: &[&str]) {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    fn digest(bytes: &[u8]) -> String {
        use std::fmt::Write;
        let mut hex = String::new();
        for b in Sha256::digest(bytes) {
            write!(hex, "{b:02x}").unwrap()
        }
        hex
    }
    fn receive(mut reader: std::process::ChildStdout) -> (std::process::ChildStdout, Value) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let value = read_frame(&mut reader);
            let _ = tx.send((reader, value));
        });
        rx.recv_timeout(std::time::Duration::from_secs(16))
            .expect("resume fixture frame")
    }
    fn read_frame(reader: &mut impl Read) -> Value {
        let mut header = [0; 4];
        reader.read_exact(&mut header).unwrap();
        let n = u32::from_be_bytes(header) as usize;
        assert!((1..=1024).contains(&n));
        let mut buf = vec![0; n];
        reader.read_exact(&mut buf).unwrap();
        let (version, value): (u8, Value) = serde_json::from_slice(&buf).unwrap();
        assert_eq!(version, 1);
        value
    }
    fn send(writer: &mut impl std::io::Write, body: String) {
        let bytes = format!("[1,{body}]");
        writer
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        writer.write_all(bytes.as_bytes()).unwrap();
        writer.flush().unwrap();
    }
    for &case in cases {
        let activate = case != "prepared";
        let content = case.ends_with("content");
        let client = if case.starts_with("offline") {
            "antigravity"
        } else {
            "codex"
        };
        let mut expected = Value::Null;
        let mut h = SyntheticParkHarness::build(client, content.then_some(&mut expected));
        let auth = h.runtime_instance_dir().join("auth.token");
        let old = fs::read(&auth).unwrap();
        let ws = dir_snapshot(&h.w);
        let slots = dir_snapshot(&h.d.join("agent-credentials"));
        let driver = |h: &SyntheticParkHarness, mode: &str, audit: Value| {
            e3b_driver(
                &h.home,
                &h.w,
                json!({"mode":mode,"audit":audit,"exe":bin_path(),"d":h.d,"r":h.r,"p":h.project_id,"w":h.w,"client":client,"expected":expected,"dir":h.f,"rt":h.runtime_instance_dir(),"reader":h.principal_id,"credential":h.credential_id,"ws":h.workspace_id,"instance":h.instance}),
            )
        };
        invoke_park_json(&h.home, PARK, None, 0);
        h.stop_cleanly_for_teardown();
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
        let reader = c.stdout.take().unwrap();
        let mut writer = c.stdin.take().unwrap();
        let (reader, hello) = receive(reader);
        let b = hello["Hello"]["b"].as_str().unwrap();
        let challenge = hello["Hello"]["challenge"].as_str().unwrap();
        assert_ne!(b, h.instance);
        let attempt = Uuid::new_v4();
        let raw = fs::read(&h.handoff).unwrap();
        let handoff: Value = serde_json::from_slice(&raw).unwrap();
        let original = fs::read_to_string(&h.profile).unwrap();
        let next = original.replacen(&h.instance, b, 1);
        let pending = h.f.join("resume-pending-v1.json");
        let key = |path: &Path| managed_key(path, false).unwrap();
        let fields = [
            ("attempt", attempt.to_string()),
            ("previous", h.instance.clone()),
            ("candidate", b.to_owned()),
            ("profile_key", key(&h.profile)),
            ("profile_sha256", digest(original.as_bytes())),
            ("next_profile_sha256", digest(next.as_bytes())),
            ("handoff_key", key(&h.handoff)),
            ("handoff_sha256", digest(&raw)),
            ("database_key", key(&h.d.join("mnemosyne.db"))),
            ("config_lock_key", key(&h.d.join("workspace-config.lock"))),
            (
                "delivery_sha256",
                handoff["delivery_sha256"].as_str().unwrap().to_owned(),
            ),
            (
                "old_auth_key",
                key(&h.runtime_instance_dir().join("auth.token")),
            ),
            (
                "agent_slot_key",
                key(&h
                    .d
                    .join("agent-credentials")
                    .join(format!("{}.token", h.credential_id))),
            ),
        ];
        let mut data = String::from("{\"version\":1");
        for (k, v) in fields {
            data.push_str(&format!(",\"{k}\":\"{v}\""))
        }
        data.push('}');
        write_private_file_atomic(&pending, data.as_bytes()).unwrap();
        let scene = dir_snapshot(&h.f);
        let pk = key(&pending);
        let hash = digest(data.as_bytes());
        let audit = if content {
            driver(&h, "audit", Value::Null)
        } else {
            Value::Null
        };
        let reconcile = |code| invoke_park_json(&h.home, RECONCILE, None, code);
        let finish = || {
            assert!(
                ws == dir_snapshot(&h.w) && slots == dir_snapshot(&h.d.join("agent-credentials"))
            );
            let ep: EndpointMetadata = serde_json::from_slice(
                &fs::read(h.runtime_instance_dir().join("endpoint.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(status_with(&ep, &old), 401);
            assert_eq!(reconcile(0)["reason"], "no_pending");
            assert_eq!(driver(&h, "read", audit.clone())["cleanup"], true);
        };
        if case == "offline" {
            let held = h.home.join("held-handoff");
            fs::rename(&h.handoff, &held).unwrap();
            assert_eq!(reconcile(1)["reason"], "record_invalid");
            fs::rename(&held, &h.handoff).unwrap();
            fs::rename(&pending, &held).unwrap();
            write_private_file_atomic(&pending, b"{}").unwrap();
            assert_eq!(reconcile(1)["reason"], "record_invalid");
            fs::remove_file(&pending).unwrap();
            fs::rename(&held, &pending).unwrap();
            assert!(scene == dir_snapshot(&h.f));
        }
        if case.starts_with("offline") {
            assert_eq!(reconcile(0)["result"], "parked");
            assert_eq!(
                key(&h.handoff),
                scene.iter().find(|x| x.0 == h.handoff).unwrap().1
            );
            assert_eq!(
                key(&h.profile),
                scene.iter().find(|x| x.0 == h.profile).unwrap().1
            );
            assert_eq!(fs::read(&h.handoff).unwrap(), raw);
            assert_eq!(reconcile(0)["reason"], "no_pending");
            if !content {
                write_private_file_atomic(
                    &pending,
                    data.replace(&attempt.to_string(), &Uuid::new_v4().to_string())
                        .as_bytes(),
                )
                .unwrap();
            }
        }
        send(
            &mut writer,
            format!(
                "{{\"Arm\":{{\"b\":\"{b}\",\"challenge\":\"{challenge}\",\"attempt\":\"{attempt}\",\"key\":\"{pk}\",\"hash\":\"{hash}\",\"millis\":14500}}}}"
            ),
        );
        if case.starts_with("offline") {
            drop(writer);
            drop(reader);
            assert!(await_daemon_exit(&mut child).is_some());
            if !content {
                assert_eq!(reconcile(0)["result"], "parked");
            }
            invoke_park_json(&h.home, PARKED, None, 0);
            invoke_park_json(&h.home, RESUME, None, 0);
            if content {
                finish()
            } else {
                invoke_park_json(&h.home, PARK, None, 0);
            }
            continue;
        }
        let (reader, prepared) = receive(reader);
        assert_eq!(prepared, json!({"Prepared":{"b":b,"attempt":attempt}}));
        let status = invoke_park_json(&h.home, &["--json", "daily", "status"], None, 3);
        assert_eq!(status["reasons"], json!(["resume_pending_observed"]));
        assert_eq!(
            invoke_park_json(&h.home, RESUME, None, 3)["reason"],
            "pending"
        );
        if !activate {
            assert_eq!(reconcile(1)["reason"], "activation_unverified");
            assert!(scene == dir_snapshot(&h.f));
        }
        if activate {
            let lock = open_configuration_lock(&h.d).unwrap();
            lock.try_lock().unwrap();
            drop(reader);
            send(
                &mut writer,
                format!("{{\"Activate\":{{\"b\":\"{b}\",\"attempt\":\"{attempt}\"}}}}"),
            );
            // The fixture has no acknowledgment. Wait for ordinary management via a
            // bounded read-only probe, never send a second ACTIVATE.
            let end = std::time::Instant::now() + Duration::from_secs(7);
            loop {
                let mut inspect = cli_command(
                    &h.d,
                    Some(&h.r),
                    None,
                    &["identity", "get-project", &h.project_id],
                );
                isolate_env(&mut inspect, &h.home);
                if inspect.output().unwrap().status.success() {
                    break;
                }
                assert!(std::time::Instant::now() < end);
                thread::sleep(Duration::from_millis(100));
            }
            assert_eq!(reconcile(3)["reason"], "busy");

            // A direct stop of B cannot establish a park handoff for B.
            if case.starts_with("exited") {
                if case != "exited" {
                    write_private_file_atomic(&h.profile, next.as_bytes()).unwrap();
                }
                if case == "exited-last" {
                    fs::remove_file(&h.handoff).unwrap();
                }
                drop(lock);
                h.admin_run(&["stop", "--expect-instance", b]);
                drop(writer);
                assert!(await_daemon_exit(&mut child).is_some());
                let stopped = dir_snapshot(&h.f);
                for _ in 0..2 {
                    let result = reconcile(3);
                    assert_eq!(result["reason"], "offline_progressed");
                    assert_eq!(result["next"], "inspect");
                    assert!(stopped == dir_snapshot(&h.f));
                }
                assert_eq!(
                    invoke_park_json(&h.home, RESUME, None, 3)["reason"],
                    "pending"
                );
                assert!(stopped == dir_snapshot(&h.f));
                assert!(!h.runtime_instance_dir().join("endpoint.json").exists());
                continue;
            }
            if matches!(case, "switched" | "last") {
                write_private_file_atomic(&h.profile, next.as_bytes()).unwrap();
            }
            if case == "last" {
                fs::remove_file(&h.handoff).unwrap();
            }
            let before = key(&h.profile);
            drop(lock);
            if case == "revoked" {
                let slot =
                    h.d.join("agent-credentials")
                        .join(format!("{}.token", h.credential_id));
                let saved = fs::read(&slot).unwrap();
                let held = h.home.join("held-slot");
                fs::rename(&slot, &held).unwrap();
                write_private_file_atomic(&slot, &saved).unwrap();
                assert_ne!(reconcile(-1)["result"], "running");
                assert!(scene == dir_snapshot(&h.f));
                fs::remove_file(&slot).unwrap();
                fs::rename(&held, &slot).unwrap();
                fs::write(&slot, b"0".repeat(saved.len())).unwrap();
                assert_eq!(reconcile(1)["reason"], "activation_unverified");
                assert!(scene == dir_snapshot(&h.f));
                fs::write(&slot, saved).unwrap();
                let extra = h.admin_run(&["identity", "create-project", "another"])["project_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                h.admin_run(&["identity", "grant", &h.principal_id, &extra, "read"]);
                assert_eq!(reconcile(3)["reason"], "reader_not_ready");
                assert!(scene == dir_snapshot(&h.f));
                h.admin_run(&["identity", "remove-grant", &h.principal_id, &extra]);
                h.admin_run(&["identity", "remove-grant", &h.principal_id, &h.project_id]);
                assert_eq!(reconcile(3)["reason"], "reader_not_ready");
                assert!(scene == dir_snapshot(&h.f));
            } else if !matches!(case, "lost" | "stale") {
                if case == "race" {
                    let start = std::sync::Barrier::new(2);
                    let run = || {
                        start.wait();
                        reconcile(-1)
                    };
                    let (x, y) = thread::scope(|s| {
                        let a = s.spawn(run);
                        (run(), a.join().unwrap())
                    });
                    assert_eq!(
                        [x, y].iter().filter(|v| v["result"] == "running").count(),
                        1
                    );
                } else {
                    assert_eq!(reconcile(0)["result"], "running");
                }
                if matches!(case, "switched" | "last") {
                    assert_eq!(before, key(&h.profile));
                }
                assert_eq!(fs::read_to_string(&h.profile).unwrap(), next);
                assert!(!pending.exists() && !h.handoff.exists());
                if content {
                    finish()
                } else {
                    invoke_park_json(&h.home, PARK, None, 0);
                }
                assert!(await_daemon_exit(&mut child).is_some());
                continue;
            }
            h.admin_run(&["stop", "--expect-instance", b]);
        }
        drop(writer);
        assert!(await_daemon_exit(&mut child).is_some());
        assert_ne!(reconcile(-1)["result"], "parked");
        assert!(scene == dir_snapshot(&h.f));
        assert!(!h.runtime_instance_dir().join("endpoint.json").exists());
    }
}
const PARKED: &[&str] = &["--json", "daily", "parked"];

pub(super) fn isolate_env(cmd: &mut Command, home: &Path) {
    let u = home.join("Library").join("Application Support");
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", &u)
        .env("XDG_DATA_HOME", &u)
        .env("APPDATA", home)
        .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
}

pub(super) fn invoke_park_json(
    home: &Path,
    args: &[&str],
    env_token: Option<&str>,
    expected_code: i32,
) -> Value {
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, home);
    if let Some(tok) = env_token {
        cmd.env(mnemosyne_platform::ENV_AUTH_TOKEN_VAR, tok);
    }
    let out = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.len() < 4096);
    assert_eq!(out.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let actual = out.status.code().unwrap();
    if expected_code >= 0 {
        assert_eq!(actual, expected_code, "args={args:?} payload={v}");
    } else {
        assert!([0, 1, 3].contains(&actual), "unexpected code {actual}: {v}");
    }
    assert_eq!(v["version"], 1);
    assert_eq!(
        v.as_object().unwrap().len(),
        if args.contains(&"reconcile") {
            5
        } else if args.contains(&"resume") {
            6
        } else if args.contains(&"status") && v.get("reader").is_some() {
            8
        } else {
            7
        },
        "fixed keys: {v}"
    );
    assert!(!v.to_string().contains("SENTINEL"));
    v
}

fn invoke_remember_json(home: &Path, bytes: &[u8], expected_code: i32) -> Value {
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, home);
    let mut child = cmd
        .args(REMEMBER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(bytes);
    let out = child.wait_with_output().unwrap();
    assert!(out.stderr.is_empty());
    assert_eq!(out.status.code(), Some(expected_code));
    serde_json::from_slice(&out.stdout).unwrap()
}

pub(super) fn dir_snapshot(root: &Path) -> Vec<(PathBuf, String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let p = entry.unwrap().path();
        if p.to_string_lossy().ends_with("-shm") {
            continue;
        }
        let dir = p.is_dir();
        let key = managed_key(&p, dir).unwrap();
        let bytes = if dir {
            out.extend(dir_snapshot(&p));
            vec![]
        } else {
            match fs::read(&p) {
                Ok(bytes) => bytes,
                #[cfg(windows)]
                Err(e) if e.raw_os_error() == Some(33) && p.ends_with("daemon.lock") => {
                    fs::metadata(&p).unwrap().len().to_le_bytes().to_vec()
                }
                Err(e) => panic!("{:?}: {e}", p.file_name()),
            }
        };
        out.push((p, key, bytes));
    }
    out.sort();
    out
}

pub(super) struct SyntheticParkHarness {
    // Drop the original child before its files, including on an assertion failure.
    pub(super) daemon: StdChildGuard,
    pub(super) _temp: TempDirGuard,
    pub(super) _ws_temp: TempDirGuard,
    pub(super) home: PathBuf,
    pub(super) f: PathBuf,
    pub(super) profile: PathBuf,
    pub(super) handoff: PathBuf,
    pub(super) d: PathBuf,
    pub(super) r: PathBuf,
    pub(super) w: PathBuf,
    pub(super) instance: String,
    pub(super) project_id: String,
    pub(super) workspace_id: String,
    pub(super) principal_id: String,
    pub(super) credential_id: String,
}

impl SyntheticParkHarness {
    pub(super) fn new(client: &str) -> Self {
        Self::build(client, None)
    }

    pub(super) fn build(client: &str, seed: Option<&mut Value>) -> Self {
        Self::build_with_ttl(client, 600, seed)
    }

    pub(super) fn build_with_ttl(client: &str, ttl_seconds: u32, seed: Option<&mut Value>) -> Self {
        #[cfg(windows)]
        let temp = {
            let path = PathBuf::from(env::var_os("USERPROFILE").unwrap())
                .join(format!("mnem-park-SENTINEL-{}", Uuid::new_v4()));
            ensure_private_dir(&path).unwrap();
            TempDirGuard(path)
        };
        #[cfg(unix)]
        let temp = TempDirGuard::new("park-SENTINEL");

        let base = fs::canonicalize(&temp.0).unwrap();
        let home = base.join("用户 park");
        let u = home.join("Library").join("Application Support");
        #[cfg(windows)]
        {
            ensure_private_dir(u.parent().unwrap()).unwrap();
            park_daily_base::create_user_base(&u);
        }
        #[cfg(unix)]
        ensure_private_dir(&u).unwrap();
        let f = u.join("mnemosyne-daily");
        let profile = f.join("target-v1.json");
        let handoff = f.join("parked-v1.json");
        let d = base.join("数据 D");
        let r = base.join("运行 R");

        let ws_temp = TempDirGuard::new("park-ws");
        let w = fs::canonicalize(&ws_temp.0).unwrap().join("工作区 根");
        fs::create_dir(&w).unwrap();
        let mut git = Command::new("git");
        isolate_env(&mut git, &home);
        assert!(
            git.current_dir(&w)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            w.join(".git/info/exclude"),
            "/.codex/config.toml\n/.agents/plugins/mnem-r/\n",
        )
        .unwrap();

        let make_cmd = |args: &[&str]| {
            let mut c = cli_command(&d, Some(&r), None, args);
            isolate_env(&mut c, &home);
            c
        };
        let mut daemon = StdChildGuard(Some(
            make_cmd(&["daemon"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let instance = await_ready(&mut daemon, &d, Some(&r)).to_string();
        let run = |args: &[&str]| -> Value {
            let out = make_cmd(args).output().unwrap();
            assert!(
                out.status.success(),
                "cmd {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let id = |args: &[&str], field: &str| run(args)[field].as_str().unwrap().to_owned();
        let project_id = id(&["identity", "create-project", "SENTINEL"], "project_id");
        let workspace_id = id(
            &[
                "identity",
                "register-workspace",
                &project_id,
                w.to_str().unwrap(),
            ],
            "workspace_id",
        );
        if let Some(output) = seed {
            *output = e3b_driver(
                &home,
                &w,
                json!({"seed":true,"exe":bin_path(),"d":d,"r":r,"p":project_id,"w":w,"client":client}),
            );
        }
        let principal_id = id(&["identity", "create-agent"], "principal_id");
        let ttl_str = ttl_seconds.to_string();
        let credential_id = id(
            &[
                "identity",
                "issue-credential",
                &principal_id,
                "--ttl-seconds",
                &ttl_str,
            ],
            "credential_id",
        );
        run(&["identity", "grant", &principal_id, &project_id, "read"]);
        run(&[
            "workspace-config",
            "apply",
            "--root",
            w.to_str().unwrap(),
            "--project-id",
            &project_id,
            "--workspace-id",
            &workspace_id,
            "--client",
            client,
            "--role",
            "read",
            "--agent-credential",
            &credential_id,
            "--idle-timeout-secs",
            "45",
            "--max-runtime-secs",
            "90",
            "--exit-on-auth-failure",
            "--confirm",
        ]);

        let q = json!({
            "version": 1,
            "data_dir": d,
            "runtime_dir": r,
            "backend": "file",
            "expected_instance": instance,
            "project_id": project_id,
            "workspace_id": workspace_id,
            "workspace_root": w,
            "principal_id": principal_id,
        });
        let remembered = invoke_remember_json(&home, &serde_json::to_vec(&q).unwrap(), 0);
        assert_eq!(remembered["binding"], "created");

        Self {
            _temp: temp,
            _ws_temp: ws_temp,
            home,
            f,
            profile,
            handoff,
            d,
            r,
            w,
            daemon,
            instance,
            project_id,
            workspace_id,
            principal_id,
            credential_id,
        }
    }

    pub(super) fn admin_run(&self, args: &[&str]) -> Value {
        self.admin_run_stdin(args, None)
    }

    fn admin_run_stdin(&self, args: &[&str], stdin_bytes: Option<&[u8]>) -> Value {
        let mut c = cli_command(&self.d, Some(&self.r), None, args);
        isolate_env(&mut c, &self.home);
        let out = if let Some(bytes) = stdin_bytes {
            let mut child = c
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = child.stdin.take().unwrap().write_all(bytes);
            child.wait_with_output().unwrap()
        } else {
            c.output().unwrap()
        };
        assert!(
            out.status.success(),
            "admin {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    pub(super) fn runtime_instance_dir(&self) -> PathBuf {
        mnemosyne_platform::paths::observation_paths(&self.d, &self.r)
            .unwrap()
            .runtime_dir
    }

    fn assert_daemon_still_running(&mut self) {
        let child = self.daemon.0.as_mut().unwrap();
        assert!(
            child.try_wait().unwrap().is_none(),
            "daemon must remain running after rejected park"
        );
    }

    pub(super) fn stop_cleanly_for_teardown(&mut self) {
        let mut tracked_pid: Option<u32> = None;
        if let Some(mut child) = self.daemon.0.take() {
            tracked_pid = Some(child.id());
            if child.try_wait().unwrap().is_none() {
                let mut c = cli_command(
                    &self.d,
                    Some(&self.r),
                    None,
                    &["stop", "--expect-instance", &self.instance],
                );
                isolate_env(&mut c, &self.home);
                let out = c.output().unwrap();
                if child.try_wait().unwrap().is_none() {
                    assert!(
                        out.status.success(),
                        "stop --expect-instance {} failed: {}",
                        self.instance,
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
            }
            let mut guard = StdChildGuard(Some(child));
            assert!(
                await_daemon_exit(&mut guard).is_some(),
                "original daemon child (pid={:?}) did not exit cleanly",
                tracked_pid
            );
        } else if let Some(ep) = self.read_live_endpoint() {
            tracked_pid = Some(ep.pid);
            let instance_str = ep.instance_id.to_string();
            self.instance = instance_str.clone();
            let mut c = cli_command(
                &self.d,
                Some(&self.r),
                None,
                &["stop", "--expect-instance", &instance_str],
            );
            isolate_env(&mut c, &self.home);
            let out = c.output().unwrap();
            assert!(
                out.status.success(),
                "stop --expect-instance {} (resumed pid={}) failed: stdout={} stderr={}",
                instance_str,
                ep.pid,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        self.wait_stopped_and_lock_free(tracked_pid, Duration::from_secs(10));
    }

    pub(super) fn stop_resumed_instance_strict(&mut self) -> (String, u32) {
        assert!(
            self.daemon.0.is_none(),
            "expected detached resumed daemon, not original child handle"
        );
        let profile: Value = serde_json::from_slice(&fs::read(&self.profile).unwrap()).unwrap();
        let expected_instance = profile["target"]["expected_instance"]
            .as_str()
            .unwrap()
            .to_owned();
        self.instance = expected_instance.clone();

        let ep = self
            .read_live_endpoint()
            .expect("expected live endpoint.json for resumed daemon before teardown");
        assert_eq!(
            ep.instance_id.to_string(),
            expected_instance,
            "live endpoint instance must match resumed profile expected_instance"
        );
        assert_ne!(ep.pid, 0, "resumed daemon endpoint pid must be non-zero");
        assert!(
            is_exact_pid_running(ep.pid),
            "resumed daemon pid={} should be running before stop",
            ep.pid
        );

        let mut c = cli_command(
            &self.d,
            Some(&self.r),
            None,
            &["stop", "--expect-instance", &expected_instance],
        );
        isolate_env(&mut c, &self.home);
        let out = c.output().unwrap();
        assert!(
            out.status.success(),
            "stop --expect-instance {} (pid={}) failed: stdout={} stderr={}",
            expected_instance,
            ep.pid,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        self.wait_stopped_and_lock_free(Some(ep.pid), Duration::from_secs(10));
        (expected_instance, ep.pid)
    }

    pub(super) fn read_live_endpoint(&self) -> Option<EndpointMetadata> {
        let ep_path = mnemosyne_platform::paths::observation_paths(&self.d, &self.r)
            .ok()?
            .endpoint_file;
        let bytes = fs::read(&ep_path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub(super) fn wait_stopped_and_lock_free(
        &self,
        mut tracked_pid: Option<u32>,
        timeout: Duration,
    ) {
        let deadline = std::time::Instant::now() + timeout;
        let ep_path = mnemosyne_platform::paths::observation_paths(&self.d, &self.r)
            .ok()
            .map(|p| p.endpoint_file);
        let lock_path = self.d.join("daemon.lock");

        loop {
            let ep_gone = ep_path.as_ref().is_none_or(|p| !p.exists());
            let lock_free = if !lock_path.exists() {
                true
            } else {
                match fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                {
                    Ok(mut f) => match f.try_lock() {
                        Ok(()) => {
                            if tracked_pid.is_none() {
                                use std::io::Read as _;
                                let mut raw = String::new();
                                if f.read_to_string(&mut raw).is_ok()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                    && let Some(p) = v["pid"].as_u64()
                                    && p > 0
                                {
                                    tracked_pid = Some(p as u32);
                                }
                            }
                            let _ = f.unlock();
                            true
                        }
                        Err(_) => false,
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    Err(_) => false,
                }
            };
            let pid_gone = tracked_pid.is_none_or(|pid| !is_exact_pid_running(pid));
            if ep_gone && lock_free && pid_gone {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "daemon teardown timed out: ep_gone={ep_gone} lock_free={lock_free} pid_gone={pid_gone} tracked_pid={tracked_pid:?} instance={}",
                self.instance
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for SyntheticParkHarness {
    fn drop(&mut self) {
        // Safety net (runs strictly BEFORE `_temp` and `_ws_temp` drop) so even a panicking
        // test never leaves a detached resumed daemon behind holding the fixture directory.
        if self.daemon.0.is_none()
            && let Some(ep) = self.read_live_endpoint()
        {
            let id = ep.instance_id.to_string();
            let mut c = cli_command(
                &self.d,
                Some(&self.r),
                None,
                &["stop", "--expect-instance", &id],
            );
            isolate_env(&mut c, &self.home);
            let _ = c.output();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let lock_path = self.d.join("daemon.lock");
            while std::time::Instant::now() < deadline {
                let lock_free = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                    .ok()
                    .and_then(|f| {
                        f.try_lock().ok().map(|()| {
                            let _ = f.unlock();
                        })
                    })
                    .is_some();
                if lock_free && !is_exact_pid_running(ep.pid) {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

pub(super) fn is_exact_pid_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // `kill -0 <pid>` exits 0 if alive (or owned by another user -> EPERM); non-zero on ESRCH.
        if let Ok(out) = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            return out.status.success();
        }
    }
    let out = Command::new("node")
        .args([
            "-e",
            "try { process.kill(Number(process.argv[1]), 0); process.exit(0); } catch (e) { process.exit(e.code === 'EPERM' ? 0 : 1); }",
            &pid.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("node exact-pid liveness check");
    out.status.success()
}

#[test]
fn daily_reconcile_rejects_overrides_and_orphans() {
    let mut h = SyntheticParkHarness::new("codex");
    let run = |args: &[&str], code| invoke_park_json(&h.home, args, None, code);
    assert_eq!(run(RECONCILE, 0)["reason"], "no_pending");
    for args in [
        &["--json", "daily", "reconcile"][..],
        &["--json", "daily", "reconcile", "--confirm", "--confirm"],
        &["--json", "daily", "reconcile", "--confirm", "--force"],
        &[
            "--json",
            "--runtime-dir",
            "SENTINEL",
            "daily",
            "reconcile",
            "--confirm",
        ],
    ] {
        assert_eq!(run(args, 2)["reason"], "invalid_input");
    }
    invoke_park_json(&h.home, RECONCILE, Some("SENTINEL"), 2);
    let tmp = h.f.join(".resume-orphan.tmp");
    write_private_file_atomic(&tmp, b"SENTINEL").unwrap();
    assert_eq!(run(RECONCILE, 1)["reason"], "record_invalid");
    assert_eq!(fs::read(&tmp).unwrap(), b"SENTINEL");
    fs::remove_file(tmp).unwrap();
    fs::rename(&h.profile, h.home.join("held-profile")).unwrap();
    assert_eq!(run(RECONCILE, 1)["reason"], "profile_missing");
    assert!(!h.profile.exists());
    h.stop_cleanly_for_teardown();
}
#[test]
fn daily_park_cli_validation_rejects_invalid_and_never_creates_base() {
    let tmp = TempDirGuard::new("park-invalid");
    for args in [
        &["--json", "daily", "park"][..],
        &["--json", "daily", "park", "--confirm", "--stdin"][..],
        &["--json", "daily", "park", "--confirm", "--force"][..],
        &[
            "--data-dir",
            "SENTINEL",
            "--json",
            "daily",
            "park",
            "--confirm",
        ][..],
        &[
            "--runtime-dir",
            "SENTINEL",
            "--json",
            "daily",
            "park",
            "--confirm",
        ][..],
        &[
            "--credential-backend",
            "file",
            "--json",
            "daily",
            "park",
            "--confirm",
        ][..],
        &["--json", "daily", "parked", "--confirm"][..],
        &["--json", "daily", "parked", "--stdin"][..],
        &["--data-dir", "SENTINEL", "--json", "daily", "parked"][..],
    ] {
        let v = invoke_park_json(&tmp.0, args, None, 2);
        assert_eq!(v["result"], "invalid");
        assert_eq!(v["shutdown"], "not_sent");
        assert_eq!(v["handoff"], "unknown");
        assert_eq!(v["reason"], "invalid_input");
        assert_eq!(v["next"], "check_input");
    }

    // Human single-line output without leaks.
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, &tmp.0);
    let out = cmd.args(["daily", "park", "SENTINEL"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(!text.contains("SENTINEL"));

    assert_eq!(
        invoke_park_json(&tmp.0, RESUME, None, 1)["reason"],
        "unavailable"
    );
    assert_eq!(
        invoke_park_json(&tmp.0, RESUME, Some("SENTINEL"), 2)["reason"],
        "invalid_input"
    );
    for args in [
        &["--json", "daily", "resume"][..],
        &["--json", "daily", "resume", "--confirm", "--confirm"],
        &["--json", "daily", "restart", "--confirm"][..],
    ] {
        let mut c = Command::new(bin_path());
        isolate_env(&mut c, &tmp.0);
        let out = c.args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stderr.is_empty());
    }

    // Missing U/F -> unavailable, never creates base or F.
    let v = invoke_park_json(&tmp.0, PARK, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    let v = invoke_park_json(&tmp.0, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    assert!(!tmp.0.join("Library").exists());
}

#[test]
fn daily_park_and_parked_codex_full_roundtrip_and_checked_compat() {
    park_roundtrip("codex");
}

#[test]
fn daily_park_and_parked_antigravity_full_roundtrip_and_checked_compat() {
    park_roundtrip("antigravity");
}

fn park_roundtrip(client: &str) {
    let mut h = SyntheticParkHarness::new(client);

    // While running, `daily parked` must report unavailable (lock busy) without mutating disk.
    let v = invoke_park_json(&h.home, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    assert!(!h.handoff.exists());

    // Capture pre-park profile & managed workspace snapshots.
    let profile_before = (
        managed_key(&h.profile, false).unwrap(),
        fs::read(&h.profile).unwrap(),
    );
    let workspace_before = dir_snapshot(&h.w);
    let db_key_before = managed_key(&h.d.join("mnemosyne.db"), false).unwrap();

    // Perform `daily park --confirm`.
    let parked = invoke_park_json(&h.home, PARK, None, 0);
    assert_eq!(
        parked,
        json!({
            "version": 1,
            "action": "park",
            "result": "parked",
            "shutdown": "clean",
            "handoff": "matched",
            "reason": "verified",
            "next": "none"
        })
    );
    // Daemon exited cleanly.
    let status = h.daemon.0.take().unwrap().wait().unwrap();
    assert!(status.success());

    // Verify endpoint absent, shutdown.json clean, WAL/SHM absent, DB key unchanged,
    // profile and managed workspace unchanged, handoff contains no secrets/paths/UUIDs.
    let inst_dir = h.runtime_instance_dir();
    assert!(!inst_dir.join("endpoint.json").exists());
    assert!(inst_dir.join("shutdown.json").exists());
    assert!(inst_dir.join("auth.token").exists());
    assert!(!h.d.join("mnemosyne.db-wal").exists());
    assert!(!h.d.join("mnemosyne.db-shm").exists());
    assert_eq!(
        managed_key(&h.d.join("mnemosyne.db"), false).unwrap(),
        db_key_before
    );
    assert_eq!(
        (
            managed_key(&h.profile, false).unwrap(),
            fs::read(&h.profile).unwrap()
        ),
        profile_before
    );
    assert_eq!(dir_snapshot(&h.w), workspace_before);

    let handoff_raw = fs::read_to_string(&h.handoff).unwrap();
    assert!(handoff_raw.len() <= 4096);
    for forbidden in [
        &h.instance,
        &h.project_id,
        &h.workspace_id,
        &h.principal_id,
        &h.credential_id,
        "SENTINEL",
    ] {
        assert!(!handoff_raw.contains(forbidden));
    }
    let handoff_json: Value = serde_json::from_str(&handoff_raw).unwrap();
    assert_eq!(handoff_json.as_object().unwrap().len(), 8);
    assert_eq!(handoff_json["version"], 1);
    assert_eq!(handoff_json["database_key"], db_key_before);

    // Run `daily parked` twice (JSON + human) and verify zero disk changes!
    let snap_f = dir_snapshot(&h.f);
    let snap_d = dir_snapshot(&h.d);
    let snap_r = dir_snapshot(&h.r);
    let snap_w = dir_snapshot(&h.w);

    for _ in 0..2 {
        let v = invoke_park_json(&h.home, PARKED, None, 0);
        assert_eq!(
            v,
            json!({
                "version": 1,
                "action": "parked",
                "result": "parked",
                "shutdown": "clean",
                "handoff": "matched",
                "reason": "observed",
                "next": "none"
            })
        );
    }
    let mut human = Command::new(bin_path());
    isolate_env(&mut human, &h.home);
    let out = human.args(["daily", "parked"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let line = String::from_utf8(out.stdout).unwrap();
    assert_eq!(line.lines().count(), 1);
    for secret in [
        &h.instance,
        &h.project_id,
        &h.workspace_id,
        &h.principal_id,
        &h.credential_id,
        "SENTINEL",
    ] {
        assert!(!line.contains(secret));
    }
    assert_eq!(dir_snapshot(&h.f), snap_f);
    assert_eq!(dir_snapshot(&h.d), snap_d);
    assert_eq!(dir_snapshot(&h.r), snap_r);
    assert_eq!(dir_snapshot(&h.w), snap_w);

    // Re-running `daily park --confirm` when handoff exists must fail with exit 3 handoff_exists,
    // without overwriting `parked-v1.json`.
    let again = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(again["result"], "attention");
    assert_eq!(again["shutdown"], "not_sent");
    assert_eq!(again["handoff"], "unknown");
    assert_eq!(again["reason"], "handoff_exists");
    assert_eq!(dir_snapshot(&h.f), snap_f);

    // Compatibility: existing `start --checked --restart-after <A>` MUST still reject active
    // workspace-config installation!
    let mut checked = cli_command(
        &h.d,
        Some(&h.r),
        None,
        &[
            "--credential-backend",
            "file",
            "start",
            "--checked",
            "--restart-after",
            &h.instance,
        ],
    );
    isolate_env(&mut checked, &h.home);
    let checked_out = checked.output().unwrap();
    assert!(
        !checked_out.status.success(),
        "checked start must continue to reject active workspace-config installation"
    );
    assert_eq!(dir_snapshot(&h.d), snap_d);
}

#[test]
fn daily_park_preflight_rejects_env_os_keyring_permissions_and_delivery_drift_without_stopping() {
    let mut h = SyntheticParkHarness::new("codex");
    let orig_profile = fs::read_to_string(&h.profile).unwrap();

    // 1. Environment token override -> exit 1 unavailable, zero stop.
    let v = invoke_park_json(&h.home, PARK, Some("mnem_env_secret_SENTINEL"), 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["shutdown"], "not_sent");
    assert_eq!(v["reason"], "unavailable");
    h.assert_daemon_still_running();

    // 2. Saved profile with os_keyring -> exit 3 unsupported_backend, zero stop.
    let os_profile = orig_profile.replace("\"backend\":\"file\"", "\"backend\":\"os_keyring\"");
    fs::write(&h.profile, &os_profile).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "not_sent");
    assert_eq!(v["handoff"], "absent");
    assert_eq!(v["reason"], "unsupported_backend");
    h.assert_daemon_still_running();
    fs::write(&h.profile, &orig_profile).unwrap();

    // 3. Unexpected file in F -> exit 1 unavailable, zero stop.
    let stray_f = h.f.join(".parked-stray.tmp");
    write_private_file_atomic(&stray_f, b"{").unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 1);
    assert_eq!(v["reason"], "unavailable");
    fs::remove_file(&stray_f).unwrap();
    h.assert_daemon_still_running();

    // 4. Extra role binding in D -> exit 3 config_changed, zero stop.
    let extra_role = h.d.join(format!("workspace-role-{}.json", "f".repeat(64)));
    write_private_file_atomic(&extra_role, b"[]").unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    fs::remove_file(&extra_role).unwrap();
    h.assert_daemon_still_running();

    // 5. Unexpected file in D -> exit 1 unavailable, zero stop.
    let stray_d = h.d.join("unexpected.bin");
    write_private_file_atomic(&stray_d, b"x").unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 1);
    assert_eq!(v["reason"], "unavailable");
    fs::remove_file(&stray_d).unwrap();
    h.assert_daemon_still_running();

    // 6. Managed file replaced with identical content -> different object key -> config_changed!
    let cfg_file = h.w.join(".codex/config.toml");
    let cfg_bytes = fs::read(&cfg_file).unwrap();
    let backup = h.w.join(".git/orig-config.toml");
    fs::rename(&cfg_file, &backup).unwrap();
    fs::write(&cfg_file, &cfg_bytes).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    fs::remove_file(&cfg_file).unwrap();
    fs::rename(&backup, &cfg_file).unwrap();
    h.assert_daemon_still_running();

    // 7. Git local exclude broken -> config_changed!
    let exclude_path = h.w.join(".git/info/exclude");
    let orig_exclude = fs::read(&exclude_path).unwrap();
    fs::write(&exclude_path, b"").unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    fs::write(&exclude_path, &orig_exclude).unwrap();
    h.assert_daemon_still_running();

    // 8. Managed file tracked in Git -> config_changed!
    let mut git_add = Command::new("git");
    isolate_env(&mut git_add, &h.home);
    assert!(
        git_add
            .current_dir(&h.w)
            .args(["add", "-f", ".codex/config.toml"])
            .status()
            .unwrap()
            .success()
    );
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    let mut git_rm = Command::new("git");
    isolate_env(&mut git_rm, &h.home);
    assert!(
        git_rm
            .current_dir(&h.w)
            .args(["rm", "--cached", "-q", ".codex/config.toml"])
            .status()
            .unwrap()
            .success()
    );
    h.assert_daemon_still_running();

    // 9. Wrong client in saved profile -> config_changed!
    let wrong_client = orig_profile.replace("\"client\":\"codex\"", "\"client\":\"antigravity\"");
    fs::write(&h.profile, &wrong_client).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    fs::write(&h.profile, &orig_profile).unwrap();
    h.assert_daemon_still_running();

    // 10. Server-side grant escalated to write -> reader_not_ready, zero stop!
    h.admin_run(&["identity", "grant", &h.principal_id, &h.project_id, "write"]);
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "reader_not_ready");
    h.assert_daemon_still_running();
    h.admin_run(&["identity", "grant", &h.principal_id, &h.project_id, "read"]);

    // 11. Extra project grant -> reader_not_ready, zero stop!
    let p2 = h.admin_run(&["identity", "create-project", "other-proj"])["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.admin_run(&["identity", "grant", &h.principal_id, &p2, "read"]);
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "reader_not_ready");
    h.assert_daemon_still_running();
    h.admin_run(&["identity", "remove-grant", &h.principal_id, &p2]);

    // 12. Second active credential -> reader_not_ready, zero stop!
    let cred2 = h.admin_run(&[
        "identity",
        "issue-credential",
        &h.principal_id,
        "--ttl-seconds",
        "600",
    ])["credential_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "reader_not_ready");
    h.assert_daemon_still_running();
    h.admin_run(&["identity", "revoke-credential", &cred2]);

    // 13. Project write protection enabled with an active write permit -> reader_not_ready, zero stop!
    h.admin_run(&[
        "identity",
        "enable-project-write-protection",
        &h.project_id,
        "--confirm",
    ]);
    h.admin_run(&["identity", "grant", &h.principal_id, &h.project_id, "write"]);
    let permit_cred = h.admin_run(&[
        "identity",
        "issue-credential",
        &h.principal_id,
        "--ttl-seconds",
        "600",
    ])["credential_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let prot_status = h.admin_run(&[
        "identity",
        "project-write-protection-status",
        &h.project_id,
        "--principal-id",
        &h.principal_id,
    ]);
    let permit_req = serde_json::to_vec(&json!({
        "project_id": h.project_id,
        "principal_id": h.principal_id,
        "credential_id": permit_cred,
        "issue_request_id": Uuid::new_v4(),
        "expected_auth_version": prot_status["grant"]["auth_version"],
        "expected_write_generation": prot_status["write_generation"],
        "ttl_ms": 60_000,
        "run_deadline_ms": prot_status["last_accepted_ms"].as_i64().unwrap() + 60_000,
        "max_writes": 2,
        "max_bytes_per_write": 4096,
        "max_total_bytes": 8192,
        "operations": [{"operation": "memory_write", "max_writes": 2}],
    }))
    .unwrap();
    let permit_id = h.admin_run_stdin(
        &["identity", "issue-project-write-permit"],
        Some(&permit_req),
    )["permit_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "reader_not_ready");
    h.assert_daemon_still_running();
    h.admin_run(&[
        "identity",
        "revoke-project-write-permit",
        &h.project_id,
        &permit_id,
    ]);
    h.admin_run(&["identity", "revoke-credential", &permit_cred]);
    h.admin_run(&["identity", "grant", &h.principal_id, &h.project_id, "read"]);

    // 14. Instance mismatch in saved profile -> binding_changed (0 cred load, 0 network, 0 stop)!
    let other_inst = orig_profile.replace(&h.instance, &Uuid::new_v4().to_string());
    fs::write(&h.profile, &other_inst).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "not_sent");
    assert_eq!(v["reason"], "binding_changed");
    fs::write(&h.profile, &orig_profile).unwrap();
    h.assert_daemon_still_running();

    // 15. Config lock held exclusively -> unavailable, zero stop!
    let held_cfg = open_configuration_lock(&h.d).unwrap();
    held_cfg.try_lock().unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["shutdown"], "not_sent");
    assert_eq!(v["reason"], "unavailable");
    drop(held_cfg);
    h.assert_daemon_still_running();

    // 16. Loosened permissions on profile dir F -> unavailable, zero stop!
    loosen_permissions_for_testing(&h.f, true).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 1);
    assert_eq!(v["reason"], "unavailable");
    h.assert_daemon_still_running();

    h.stop_cleanly_for_teardown();
}

#[test]
fn daily_park_antigravity_slot_conflict_rejects_without_stopping() {
    let mut h = SyntheticParkHarness::new("antigravity");
    let conflict = h.w.join(".agents/plugins/other-slot");
    fs::create_dir(&conflict).unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "not_sent");
    assert_eq!(v["reason"], "config_changed");
    h.assert_daemon_still_running();
    fs::remove_dir(&conflict).unwrap();

    let extra_mcp = h.w.join(".agents/mcp_config.json");
    fs::write(&extra_mcp, b"{}").unwrap();
    let v = invoke_park_json(&h.home, PARK, None, 3);
    assert_eq!(v["reason"], "config_changed");
    h.assert_daemon_still_running();
    fs::remove_file(&extra_mcp).unwrap();

    h.stop_cleanly_for_teardown();
}

#[test]
fn daily_park_concurrent_double_park_allows_at_most_one_winner() {
    let mut h = SyntheticParkHarness::new("codex");
    let gate = std::sync::Barrier::new(2);
    let results = thread::scope(|scope| {
        let home = &h.home;
        let run_one = || {
            gate.wait();
            invoke_park_json(home, PARK, None, -1)
        };
        let a = scope.spawn(run_one);
        let b = run_one();
        [a.join().unwrap(), b]
    });
    let winners = results
        .iter()
        .filter(|v| v["result"] == "parked" && v["reason"] == "verified")
        .count();
    assert_eq!(
        winners, 1,
        "exactly one concurrent park may win: {results:?}"
    );
    for loser in results.iter().filter(|v| v["result"] != "parked") {
        assert_eq!(
            loser["shutdown"], "not_sent",
            "loser must not dispatch: {loser}"
        );
        assert!(
            loser["reason"] == "unavailable" || loser["reason"] == "handoff_exists",
            "unexpected loser reason: {loser}"
        );
    }
    let _ = h.daemon.0.take().unwrap().wait().unwrap();
    let check = invoke_park_json(&h.home, PARKED, None, 0);
    assert_eq!(check["reason"], "observed");
}

#[test]
fn daily_parked_offline_fault_cases_preserve_scene_and_never_fabricate_handoff() {
    let mut h = SyntheticParkHarness::new("codex");
    // Park cleanly first to establish valid post-stop state + handoff.
    invoke_park_json(&h.home, PARK, None, 0);
    let _ = h.daemon.0.take().unwrap().wait().unwrap();
    let orig_handoff = fs::read(&h.handoff).unwrap();
    let inst_dir = h.runtime_instance_dir();

    // 1. Missing handoff despite clean shutdown on disk (simulates lost ACK / manual stop)
    //    -> exit 3 attention/not_confirmed, shutdown=clean, handoff=absent; NEVER creates handoff!
    fs::remove_file(&h.handoff).unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 3);
    assert_eq!(
        v,
        json!({
            "version": 1,
            "action": "parked",
            "result": "attention",
            "shutdown": "clean",
            "handoff": "absent",
            "reason": "not_confirmed",
            "next": "inspect"
        })
    );
    assert!(!h.handoff.exists());
    write_private_file_atomic(&h.handoff, &orig_handoff).unwrap();
    // Note: replacing handoff creates a new object key, which is fine because parked-v1.json's own
    // key isn't self-referenced; verify parked passes again!
    assert_eq!(
        invoke_park_json(&h.home, PARKED, None, 0)["reason"],
        "observed"
    );

    // 2. Shutdown receipt with failures -> exit 1 failed/shutdown_failed!
    // Keep the original receipt object alive across replacements so Unix cannot recycle its inode.
    let receipt_path = inst_dir.join("shutdown.json");
    let orig_receipt_key = managed_key(&receipt_path, false).unwrap();
    let orig_receipt = fs::read(&receipt_path).unwrap();
    let orig_receipt_alive = h.r.join("orig-shutdown-alive.json");
    fs::rename(&receipt_path, &orig_receipt_alive).unwrap();
    let mut failed_receipt: Value = serde_json::from_slice(&orig_receipt).unwrap();
    failed_receipt["failures"] = json!(["wal_checkpoint"]);
    write_private_file_atomic(&receipt_path, &serde_json::to_vec(&failed_receipt).unwrap())
        .unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["shutdown"], "failed");
    assert_eq!(v["reason"], "shutdown_failed");
    // Restore original receipt bytes onto a distinct object key -> rejected as binding_changed!
    write_private_file_atomic(&receipt_path, &orig_receipt).unwrap();
    assert_ne!(managed_key(&receipt_path, false).unwrap(), orig_receipt_key);
    let v = invoke_park_json(&h.home, PARKED, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "clean");
    assert_eq!(v["handoff"], "unknown");
    assert_eq!(v["reason"], "binding_changed");
    fs::remove_file(&orig_receipt_alive).unwrap();

    // Re-sync handoff's shutdown_key to current receipt_path so we can test the remaining cases.
    let mut synced: Value = serde_json::from_slice(&orig_handoff).unwrap();
    synced["shutdown_key"] = json!(managed_key(&receipt_path, false).unwrap());
    write_private_file_atomic(&h.handoff, &serde_json::to_vec(&synced).unwrap()).unwrap();
    assert_eq!(
        invoke_park_json(&h.home, PARKED, None, 0)["reason"],
        "observed"
    );

    // 3. Residual endpoint.json -> exit 1 unavailable, endpoint NOT deleted!
    let ep_path = inst_dir.join("endpoint.json");
    write_private_file_atomic(&ep_path, b"{}").unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    assert!(ep_path.exists());
    fs::remove_file(&ep_path).unwrap();

    // 4. Residual WAL after stop -> exit 1 unavailable, WAL NOT deleted!
    let wal_path = h.d.join("mnemosyne.db-wal");
    write_private_file_atomic(&wal_path, b"wal").unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    assert!(wal_path.exists());
    fs::remove_file(&wal_path).unwrap();

    // 5. Original daemon.lock held busy by another process -> exit 1 unavailable!
    let busy = mnemosyne_platform::lock::HeldExistingLock::try_lock_exclusive(
        &h.d.join("daemon.lock"),
        &managed_key(&h.d.join("daemon.lock"), false).unwrap(),
    )
    .unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 1);
    assert_eq!(v["result"], "failed");
    assert_eq!(v["reason"], "unavailable");
    drop(busy);

    // 6. Managed config drift after stop -> exit 3 attention/config_changed!
    let cfg_path = h.w.join(".codex/config.toml");
    let orig_cfg = fs::read(&cfg_path).unwrap();
    fs::write(&cfg_path, b"drifted = true\n").unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "clean");
    assert_eq!(v["reason"], "config_changed");
    fs::write(&cfg_path, &orig_cfg).unwrap();
    assert_eq!(
        invoke_park_json(&h.home, PARKED, None, 0)["reason"],
        "observed"
    );

    // 7. Database file replaced with identical content -> new object key K2 != K -> binding_changed!
    let db_path = h.d.join("mnemosyne.db");
    let db_bytes = fs::read(&db_path).unwrap();
    let kept_old_db = h.r.join("kept-old-db");
    fs::rename(&db_path, &kept_old_db).unwrap();
    write_private_file_atomic(&db_path, &db_bytes).unwrap();
    let v = invoke_park_json(&h.home, PARKED, None, 3);
    assert_eq!(v["result"], "attention");
    assert_eq!(v["shutdown"], "clean");
    assert_eq!(v["handoff"], "unknown");
    assert_eq!(v["reason"], "binding_changed");
    fs::remove_file(&db_path).unwrap();
    fs::rename(&kept_old_db, &db_path).unwrap();
    assert_eq!(
        invoke_park_json(&h.home, PARKED, None, 0)["reason"],
        "observed"
    );
}

#[test]
fn daily_park_lost_ack_and_malformed_ack_never_publish_handoff_even_when_disk_clean() {
    use mnemosyne_platform::{
        DataDirLock, endpoint::publish_endpoint_atomic, paths::observation_paths,
        remove_endpoint_if_exists, write_shutdown_outcome,
    };
    use mnemosyne_protocol::{
        CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
        DaemonStatusPayload, ENDPOINT_SCHEMA_VERSION, EndpointMetadata, PhaseCapabilities,
        ShutdownOutcome, StorageHealthSummary,
        overview::{
            OVERVIEW_VERSION, OverviewClockState, OverviewCountState, OverviewCredentials,
            OverviewGrantState, OverviewOtherGrants, OverviewPermit, OverviewPermitState,
            OverviewProjectState, OverviewProtectionState, OverviewResponse, OverviewSubjectState,
            OverviewWorkspaceState, ServerFacts,
        },
    };
    use std::{
        io::{ErrorKind, Read as _, Write as _},
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
        time::Instant,
    };

    fn remaining_before(deadline: Instant, step: &str) -> Duration {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .unwrap_or_else(|| panic!("mock server timed out during {step}"))
    }

    fn accept_before(
        listener: &TcpListener,
        deadline: Instant,
        step: usize,
    ) -> std::net::TcpStream {
        loop {
            match listener.accept() {
                Ok((sock, _)) => {
                    sock.set_nonblocking(false).unwrap();
                    let rem = remaining_before(deadline, "accept");
                    sock.set_read_timeout(Some(rem)).unwrap();
                    sock.set_write_timeout(Some(rem)).unwrap();
                    return sock;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    let rem = remaining_before(deadline, &format!("accept request #{step}"));
                    thread::sleep(Duration::from_millis(10).min(rem));
                }
                Err(err) => panic!("mock server accept failed on request #{step}: {err}"),
            }
        }
    }

    fn read_http_sync(stream: &mut std::net::TcpStream, deadline: Instant) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let rem = remaining_before(deadline, "read request headers");
            stream.set_read_timeout(Some(rem)).unwrap();
            stream.read_exact(&mut byte).unwrap();
            buf.push(byte[0]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let header_end = pos + 4;
                let headers = String::from_utf8(buf[..header_end].to_vec()).unwrap();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                assert!(content_len <= 16_384, "unexpectedly large request body");
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let rem = remaining_before(deadline, "read request body");
                    stream.set_read_timeout(Some(rem)).unwrap();
                    stream.read_exact(&mut body).unwrap();
                }
                return (headers, body);
            }
        }
    }

    fn write_json_sync(
        stream: &mut std::net::TcpStream,
        status: u16,
        body: &[u8],
        deadline: Instant,
    ) {
        let rem = remaining_before(deadline, "write response");
        stream.set_write_timeout(Some(rem)).unwrap();
        let head = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
    }

    let mut h = SyntheticParkHarness::new("codex");
    h.stop_cleanly_for_teardown();

    let paths = observation_paths(&h.d, &h.r).unwrap();
    let instance_id = Uuid::parse_str(&h.instance).unwrap();

    // Test both: (1) Lost ACK (socket dropped after POST /shutdown), and
    //            (2) Malformed 200 ACK (JSON array form `["<id>","shutting_down"]`).
    for malformed_ack in [false, true] {
        let receipt_path = paths.runtime_dir.join("shutdown.json");
        if receipt_path.exists() {
            fs::remove_file(&receipt_path).unwrap();
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let lock = DataDirLock::try_acquire(&paths.lock_file, instance_id).unwrap();
        let ep = EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id,
            data_dir_id: paths.data_dir_id.clone(),
            pid: std::process::id(),
            http_addr: addr,
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: 100,
            credential_backend: CredentialBackendKind::ProtectedSecretFile,
            credential_generation: 1,
            credential_revoked: false,
        };
        let pub_guard = publish_endpoint_atomic(&paths, &ep).unwrap();
        assert!(pub_guard.is_some());

        let shutdown_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&shutdown_hits);
        let paths_bg = paths.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        let server_thread = thread::spawn(move || {
            let mut lock_opt = Some(lock);
            let mut pub_opt = pub_guard;
            for step in 1..=3 {
                let mut sock = accept_before(&listener, deadline, step);
                let (head, body) = read_http_sync(&mut sock, deadline);
                let first_line = head.lines().next().unwrap_or("");
                if first_line.starts_with("GET /control/v1/status ") {
                    let payload = DaemonStatusPayload {
                        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
                        instance_id,
                        http_addr: addr,
                        credential_backend: CredentialBackendKind::ProtectedSecretFile,
                        credential_generation: 1,
                        recovered_stale_instance: None,
                        rejected_connections: 0,
                        storage: StorageHealthSummary {
                            sqlite_version: "3.54.1".to_owned(),
                            schema_version: 14,
                            journal_mode: "wal".to_owned(),
                            foreign_keys_enabled: true,
                            integrity_ok: true,
                        },
                        capabilities: PhaseCapabilities {
                            daily_reader_v1: true,
                            daily_reissue_v1: true,
                            overview_v1: true,
                            project_write_permits_v1: true,
                            singleton_daemon: true,
                            streamable_http_mcp: true,
                            stdio_bridge: true,
                            credential_rotation: true,
                            project_memory_crud: false,
                            memory_transactions: true,
                            clock_recovery_write_generation: true,
                        },
                    };
                    write_json_sync(
                        &mut sock,
                        200,
                        &serde_json::to_vec(&payload).unwrap(),
                        deadline,
                    );
                } else if first_line.starts_with("POST /control/v1/daily-reader ") {
                    let req: Value = serde_json::from_slice(&body).unwrap();
                    let req_id = Uuid::parse_str(req["request_id"].as_str().unwrap()).unwrap();
                    let resp = mnemosyne_protocol::daily_reader::DailyReaderResponse {
                        version: mnemosyne_protocol::daily_reader::DAILY_READER_VERSION,
                        request_id: req_id,
                        instance_id,
                        credential_generation: 1,
                        facts: mnemosyne_protocol::daily_reader::DailyReaderFacts {
                            status: mnemosyne_protocol::daily_reader::DailyReaderStatus::Active,
                            credential_kind:
                                mnemosyne_protocol::daily_reader::DailyReaderCredentialKind::Legacy,
                            reissue_eligible: true,
                            remaining_ms_at_sample: Some(60_000),
                            reasons: vec![],
                        },
                    };
                    write_json_sync(
                        &mut sock,
                        200,
                        &serde_json::to_vec(&resp).unwrap(),
                        deadline,
                    );
                } else if first_line.starts_with("POST /control/v1/overview ") {
                    let req: Value = serde_json::from_slice(&body).unwrap();
                    let req_id = Uuid::parse_str(req["request_id"].as_str().unwrap()).unwrap();
                    let resp = OverviewResponse {
                        version: OVERVIEW_VERSION,
                        request_id: req_id,
                        instance_id,
                        credential_generation: 1,
                        facts: ServerFacts {
                            project: OverviewProjectState::Registered,
                            workspace: OverviewWorkspaceState::Matched,
                            subject: OverviewSubjectState::Agent,
                            grant: OverviewGrantState::Read,
                            other_grants: OverviewOtherGrants::No,
                            credentials: Some(OverviewCredentials {
                                state: OverviewCountState::Known,
                                active: Some(1),
                                expired: Some(0),
                                revoked: Some(0),
                                undetermined: Some(0),
                                pending: Some(0),
                            }),
                            protection: OverviewProtectionState::Disabled,
                            clock: OverviewClockState::Available,
                            permit: Some(OverviewPermit::state_only(
                                OverviewPermitState::NotApplicable,
                            )),
                        },
                    };
                    write_json_sync(
                        &mut sock,
                        200,
                        &serde_json::to_vec(&resp).unwrap(),
                        deadline,
                    );
                } else if first_line.starts_with("POST /control/v1/shutdown ") {
                    hits_clone.fetch_add(1, Ordering::AcqRel);
                    if malformed_ack {
                        let bad = format!(r#"["{instance_id}","shutting_down"]"#);
                        write_json_sync(&mut sock, 200, bad.as_bytes(), deadline);
                    }
                    // Drop socket (lost ACK when !malformed_ack), then perform clean disk shutdown.
                    drop(sock);
                    pub_opt.take();
                    remove_endpoint_if_exists(&paths_bg, instance_id).unwrap();
                    write_shutdown_outcome(
                        &paths_bg,
                        &ShutdownOutcome {
                            instance_id,
                            data_dir_id: paths_bg.data_dir_id.clone(),
                            failures: vec![],
                        },
                    )
                    .unwrap();
                    lock_opt.take();
                    break;
                } else {
                    panic!("unexpected HTTP request: {first_line}");
                }
            }
        });

        let parked = invoke_park_json(&h.home, PARK, None, 1);
        server_thread.join().unwrap();
        assert_eq!(
            parked,
            json!({
                "version": 1,
                "action": "park",
                "result": "unknown",
                "shutdown": "unknown",
                "handoff": "unknown",
                "reason": "stop_unknown",
                "next": "parked"
            })
        );
        assert_eq!(shutdown_hits.load(Ordering::Acquire), 1);
        assert!(
            !h.handoff.exists(),
            "lost or malformed ACK must NEVER publish parked-v1.json even when disk shutdown is clean"
        );

        // Subsequent `daily parked` must report clean + absent + not_confirmed and NOT fabricate handoff.
        let check = invoke_park_json(&h.home, PARKED, None, 3);
        assert_eq!(
            check,
            json!({
                "version": 1,
                "action": "parked",
                "result": "attention",
                "shutdown": "clean",
                "handoff": "absent",
                "reason": "not_confirmed",
                "next": "inspect"
            })
        );
        assert!(!h.handoff.exists());
    }
}

pub(super) fn e3b_driver(home: &Path, w: &Path, args: Value) -> Value {
    let mut cmd = Command::new("node");
    isolate_env(&mut cmd, home);
    let mut c = cmd
        .arg("--no-warnings")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/e3b.mjs"
        ))
        .current_dir(w)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(args.to_string().as_bytes())
        .unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "isolated acceptance driver");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
#[ignore = "local E.3b synthetic acceptance with Node 24"]
fn e3b_content_loop() {
    for client in ["codex", "antigravity"] {
        let mut expected = Value::Null;
        let mut h = SyntheticParkHarness::build(client, Some(&mut expected));
        let result = e3b_driver(
            &h.home,
            &h.w,
            json!({"mode":"normal","exe":bin_path(),"d":h.d,"r":h.r,"p":h.project_id,"w":h.w,"client":client,"expected":expected,"dir":h.f,"rt":h.runtime_instance_dir(),"reader":h.principal_id,"credential":h.credential_id,"ws":h.workspace_id,"instance":h.instance}),
        );
        assert!(h.daemon.0.take().unwrap().wait().unwrap().success());
        assert_eq!(result["cleanup"], true);
        eprintln!("{client} {result}");
    }
}
