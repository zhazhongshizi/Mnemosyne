use super::*;

#[test]
fn summary_and_stop_require_the_original_live_publication() {
    let temp = TempDirGuard::new("targeted 控制");
    let root = fs::canonicalize(&temp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    let run = |args: &[&str]| run_cli_args(&d, Some(&r), None, args);
    assert_eq!(run(&["status", "--summary"]).1["state"], "unknown");
    assert!(!d.exists() && !r.exists());
    let mut first = foreground_daemon(&d, Some(&r));
    let a = await_ready(&mut first, &d, Some(&r)).to_string();
    let paths = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
    let before = fs::read(&paths.lock_file).ok();
    let summary = ["status", "--summary", "--expect-instance", &a];
    let stop = ["stop", "--expect-instance", &a];
    assert_eq!(run(&["status", "--summary"]).1["state"], "local_only");
    let (code, result) = run(&summary);
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["instance_id"], a);
    assert_eq!(result["state"], "running");
    assert_eq!(result["schema_version"], 14);
    assert!(!result.to_string().contains("127.0.0.1"));
    assert_eq!(run(&["token", "rotate"]).0, 0);
    assert_eq!(run(&summary).0, 0);
    assert_eq!(fs::read(&paths.lock_file).ok(), before);
    let wrong = Uuid::new_v4().to_string();
    assert_eq!(
        run(&["stop", "--expect-instance", &wrong]).1["state"],
        "instance_changed"
    );
    let alt = root.join("alt");
    let (_, result) = run_cli_args(&d, Some(&alt), None, &summary);
    assert_eq!(result["reason"], "lock_busy_no_endpoint");
    assert!(!alt.exists());
    let old = fs::read(&paths.endpoint_file).unwrap();
    let (code, result) = run(&stop);
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["expected_shutdown"], "clean");
    assert!(await_daemon_exit(&mut first).unwrap().success());
    assert!(paths.secret_file.exists());
    let (code, result) = run(&summary);
    assert_eq!(code, 6);
    assert_eq!(result["expected_shutdown"], "clean");
    assert_eq!(run(&stop).0, 6);
    write_private_file_atomic(&paths.endpoint_file, &old).unwrap();
    assert_eq!(run(&summary).1["state"], "stale_candidate");
    // A competing reader must not look like the publisher, even when a
    // different daemon is holding the data lock.
    let observer = fs::File::open(&paths.endpoint_file).unwrap();
    observer.try_lock_shared().unwrap();
    let mut second = foreground_daemon(&d, Some(&alt));
    let b = await_ready(&mut second, &d, Some(&alt)).to_string();
    assert_ne!(a, b);
    for args in [&summary[..], &stop[..]] {
        let (code, result) = run(args);
        assert_eq!(code, 1);
        assert_eq!(result["reason"], "ownership_unverified");
        assert_ne!(result["expected_shutdown"], "clean");
    }
    assert_eq!(fs::read(&paths.endpoint_file).unwrap(), old);
    assert_eq!(
        run_cli_args(&d, Some(&alt), None, &["stop", "--expect-instance", &b]).0,
        0
    );
    assert!(await_daemon_exit(&mut second).unwrap().success());
    drop(observer);
}

#[test]
fn summary_preserves_damaged_or_untrusted_discovery_and_redacts_errors() {
    let temp = TempDirGuard::new("summary-redaction");
    let root = fs::canonicalize(&temp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
    let id = Uuid::new_v4();
    let uuid = id.to_string();
    let summary = ["status", "--summary", "--expect-instance", &uuid];
    let run = || run_cli_args(&d, Some(&r), None, &summary);
    assert_eq!(run().1["reason"], "missing_lock");
    assert!(!p.lock_file.exists());
    let lock = mnemosyne_platform::DataDirLock::try_acquire(&p.lock_file, id).unwrap();
    assert_eq!(run().1["reason"], "lock_busy_no_endpoint");
    for bytes in [
        b"private-raw-reason".to_vec(),
        vec![b'x'; 8193],
        br#"{"control_protocol_version":"99.0","unexpected":"private-raw-reason"}"#.to_vec(),
    ] {
        write_private_file_atomic(&p.endpoint_file, &bytes).unwrap();
        let (code, v) = run();
        assert_eq!(code, 1);
        assert!(matches!(v["state"].as_str(), Some("damaged" | "blocked")));
        assert!(v.to_string().len() < 8192);
        let plain = Command::new(bin_path())
            .arg("--data-dir")
            .arg(&d)
            .arg("--runtime-dir")
            .arg(&r)
            .args(["--credential-backend", "file"])
            .args(summary)
            .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
            .output()
            .unwrap();
        assert!(plain.stderr.is_empty());
        for text in [v.to_string(), String::from_utf8(plain.stdout).unwrap()] {
            assert!(!text.contains("private-raw-reason") && !text.contains("summary-redaction"));
        }
        assert_eq!(fs::read(&p.endpoint_file).unwrap(), bytes);
    }
    assert_eq!(
        run_cli_args(&d, Some(&r), Some("invalid-test-override"), &summary).1["reason"],
        "environment_override"
    );
    mnemosyne_platform::loosen_permissions_for_testing(&p.endpoint_file, false).unwrap();
    assert_eq!(run().1["state"], "blocked");
    assert!(!p.db_file.exists() && !p.secret_file.exists());
    drop(lock);
    mnemosyne_platform::loosen_permissions_for_testing(&p.lock_file, false).unwrap();
    assert_eq!(run().1["reason"], "lock_unreadable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn targeted_stop_distinguishes_lost_ack_and_receipt_failures() {
    use mnemosyne_platform::{DataDirLock, endpoint::hold_publication, write_shutdown_outcome};
    use mnemosyne_protocol::{CredentialBackendKind, ShutdownFailure, ShutdownOutcome};
    for case in ["lost", "missing", "wrong", "failed", "busy"] {
        let temp = TempDirGuard::new("targeted-shutdown");
        let root = fs::canonicalize(&temp.0).unwrap();
        let d = root.join("data");
        let r = root.join("runtime");
        let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
        let id = Uuid::new_v4();
        let lock = DataDirLock::try_acquire(&p.lock_file, id).unwrap();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let ep = EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.into(),
            data_dir_id: p.data_dir_id.clone(),
            instance_id: id,
            pid: std::process::id(),
            http_addr: listener.local_addr().unwrap(),
            mcp_path: DEFAULT_MCP_PATH.into(),
            control_path: DEFAULT_CONTROL_PATH.into(),
            started_at_unix_ms: 1,
            credential_backend: CredentialBackendKind::ProtectedSecretFile,
            credential_generation: 1,
            credential_revoked: false,
        };
        CredentialManager::new(&p, CredentialPolicy::ProtectedFileOnly)
            .initialize_or_rotate(true)
            .unwrap();
        write_endpoint_atomic(&p, &ep).unwrap();
        let publication = hold_publication(&p, &ep).unwrap();
        let child = TokioCommand::from(cli_command(
            &d,
            Some(&r),
            None,
            &[
                "stop",
                "--expect-instance",
                &id.to_string(),
                "--wait-ms",
                "300",
            ],
        ))
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n{}") {
            assert!(req.len() < 8192);
            req.push(
                tokio::time::timeout(Duration::from_secs(2), sock.read_u8())
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        assert!(req.starts_with(b"POST /control/v1/shutdown "));
        if case != "lost" {
            let ack = json!({"instance_id":id,"status":"shutting_down"}).to_string();
            sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ack}",
                    ack.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
        drop(sock);
        if case != "missing" {
            write_shutdown_outcome(
                &p,
                &ShutdownOutcome {
                    instance_id: if case == "wrong" { Uuid::new_v4() } else { id },
                    data_dir_id: p.data_dir_id.clone(),
                    failures: if case == "failed" {
                        vec![ShutdownFailure::WalCheckpoint]
                    } else {
                        vec![]
                    },
                },
            )
            .unwrap();
        }
        if case != "busy" {
            drop(publication);
            fs::remove_file(&p.endpoint_file).unwrap();
            drop(lock);
        }
        let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        if case == "failed" {
            assert_eq!(result["state"], "shutdown_failed");
            assert_eq!(result["failures"], json!(["wal_checkpoint"]));
        } else {
            assert_eq!(result["state"], "outcome_unknown", "{case}");
            assert_eq!(
                result["expected_shutdown"],
                if case == "lost" {
                    "clean"
                } else {
                    "unverified"
                }
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    }
}

#[test]
fn targeted_argument_errors_are_redacted_even_before_runtime_start() {
    for args in [
        &["status", "--summary", "--expect-instance", "private-value"][..],
        &["stop", "--expect-instance=private-value"],
        &[
            "stop",
            "--expect-instance",
            "11111111-1111-4111-8111-111111111111",
            "--wait-ms",
            "private-value",
        ],
        &[
            "--credential-backend",
            "private-value",
            "status",
            "--summary",
        ],
    ] {
        for json in [false, true] {
            let mut command = Command::new(bin_path());
            if json {
                command.arg("--json");
            }
            let out = command.args(args).output().unwrap();
            assert_eq!(out.status.code(), Some(2));
            assert!(out.stderr.is_empty());
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(!text.contains("private-value"));
            if json {
                let report: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(report["version"], 1);
                assert_eq!(report["state"], "invalid_arguments");
                assert_eq!(report["reason"], "invalid_cli_input");
            } else {
                assert!(text.starts_with("invalid_arguments "));
            }
        }
    }
    let legacy = Command::new(bin_path())
        .args(["status", "--bad-option"])
        .output()
        .unwrap();
    assert_eq!(legacy.status.code(), Some(2));
    assert!(
        String::from_utf8(legacy.stderr)
            .unwrap()
            .contains("--bad-option")
    );
    let help = Command::new(bin_path())
        .args(["status", "--summary", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--expect-instance")
    );
}
