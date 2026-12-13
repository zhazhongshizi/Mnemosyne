use super::*;

// The intermediate Rust host forwards its stdout. On Windows that can leave
// additional inheritable copies distinct from the launcher's three std handles.
#[cfg(windows)]
#[test]
fn checked_nested_host_releases_outer_stdout_before_daemon_shutdown() {
    use std::{io::BufRead, sync::mpsc};
    const MARKER: &str = "MNEMOSYNE_TEST_NESTED_CHECKED_HOST";
    if let Some(path) = env::var_os(MARKER) {
        let root = PathBuf::from(path);
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("mnemosyne-cli-checked-nested-")
        );
        assert!(
            cli_command(
                &root.join("data"),
                Some(&root.join("runtime")),
                None,
                &["start", "--checked", "--init-empty"]
            )
            .status()
            .unwrap()
            .success()
        );
        return;
    }
    let tmp = TempDirGuard::new("checked-nested");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let mut host = StdChildGuard(Some(
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "checked_start::checked_nested_host_releases_outer_stdout_before_daemon_shutdown",
                "--nocapture",
            ])
            .env(MARKER, &root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let output = host.0.as_mut().unwrap().stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            let line = line.unwrap();
            if let Some(value) = line.trim().strip_prefix("\"instance_id\":") {
                let id: Uuid = serde_json::from_str(value.trim().trim_end_matches(',')).unwrap();
                tx.send(Some(id)).unwrap();
            }
        }
        tx.send(None).unwrap();
    });
    let a = rx
        .recv_timeout(Duration::from_secs(12))
        .unwrap()
        .unwrap()
        .to_string();
    let eof = rx.recv_timeout(Duration::from_secs(5));
    let result = run_cli_args(&d, Some(&r), None, &["stop", "--expect-instance", &a]);
    assert_eq!(result.0, 0, "{result:?}");
    assert_eq!(eof, Ok(None), "daemon retained the outer host output pipe");
    reader.join().unwrap();
    assert!(await_daemon_exit(&mut host).unwrap().success());
}

#[test]
fn checked_start_lifecycle() {
    let tmp = TempDirGuard::new("checked 启动");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    let run = |args: &[&str]| run_cli_args(&d, Some(&r), None, args);
    let init = ["start", "--checked", "--init-empty"];
    assert_eq!(run(&init).1["state"], "blocked");
    assert!(!d.exists() && !r.exists());
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let (code, first) = run(&init);
    assert_eq!(code, 0, "{first}");
    let a = first["instance_id"].as_str().unwrap();
    assert_eq!(first["state"], "ready");
    assert_eq!(first["persistence"], "unknown");
    assert!(!first.to_string().contains("127.0.0.1"));
    assert_eq!(run(&["start", "--checked"]).1["state"], "local_only");
    assert_ne!(run(&init).0, 0);
    let existing = run(&["start", "--checked", "--expect-instance", a]).1;
    assert_eq!(existing["state"], "already_running");
    assert_eq!(existing["instance_id"], a);
    let wrong = Uuid::new_v4().to_string();
    assert_eq!(
        run(&["start", "--checked", "--expect-instance", &wrong]).1["state"],
        "instance_changed"
    );
    assert_eq!(run(&["stop", "--expect-instance", a]).0, 0);
    assert_ne!(run(&["start", "--checked", "--expect-instance", a]).0, 0);
    assert_ne!(run(&["start", "--checked", "--restart-after", &wrong]).0, 0);
    let restart = ["start", "--checked", "--restart-after", a];
    let second = run(&restart).1;
    assert_eq!(second["state"], "ready", "{second}");
    let b = second["instance_id"].as_str().unwrap();
    assert_ne!(a, b);
    assert_eq!(run(&["status", "--summary", "--expect-instance", b]).0, 0);
    assert_eq!(run(&["stop", "--expect-instance", b]).0, 0);
    assert_ne!(run(&restart).0, 0);
}

#[test]
fn checked_start_fails_closed_without_initializing_or_echoing_input() {
    let tmp = TempDirGuard::new("checked-deny");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let init = ["start", "--checked", "--init-empty"];
    assert_ne!(
        run_cli_args(&d, Some(&r), Some("private-marker"), &init).0,
        0
    );
    for backend in ["auto", "os-keyring"] {
        let output = Command::new(bin_path())
            .arg("--data-dir")
            .arg(&d)
            .arg("--runtime-dir")
            .arg(&r)
            .args(["--credential-backend", backend, "--json"])
            .args(init)
            .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
    }
    assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&r).unwrap().count(), 0);
    let witness = d.join(".offline-recovery-witness-v1");
    fs::write(&witness, b"private-marker").unwrap();
    for tail in [
        vec!["--init-empty"],
        vec!["--init-empty", "--wait-ms", "199"],
        vec!["--wait-ms", "30001"],
        vec!["--restart-after", "private-marker"],
        vec!["--init-empty", "--expect-instance", "private-marker"],
    ] {
        let output = cli_command(&d, Some(&r), None, &["start", "--checked"])
            .args(tail)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stderr.is_empty());
        let s = String::from_utf8(output.stdout).unwrap();
        assert!(!s.contains("private-marker") && !s.contains("checked-deny"));
        assert!(serde_json::from_str::<Value>(&s).unwrap()["state"].is_string());
    }
    assert_eq!(fs::read(&witness).unwrap(), b"private-marker");
    assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&r).unwrap().count(), 0);
}

#[test]
fn checked_start_race_has_one_announced_winner_and_never_adopts_it() {
    let tmp = TempDirGuard::new("checked-race");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let results = thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    run_cli_args(&d, Some(&r), None, &["start", "--checked", "--init-empty"])
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    let ids: Vec<_> = results
        .iter()
        .filter_map(|(_, v)| v["instance_id"].as_str())
        .collect();
    assert_eq!(ids.len(), 1, "{results:?}");
    let a = ids[0];
    assert_eq!(
        run_cli_args(&d, Some(&r), None, &["stop", "--expect-instance", a]).0,
        0
    );
    assert_eq!(
        results
            .iter()
            .filter(|(code, v)| *code == 0 && v["state"] == "ready")
            .count(),
        1
    );
    assert!(
        results
            .iter()
            .all(|(code, v)| *code == 0 || (*code == 1 && v["state"].is_string()))
    );
}

#[test]
fn checked_start_child_survives_a_closed_announcement_reader() {
    use mnemosyne_platform::{
        paths::{checked::preflight, observation_paths},
        read_endpoint_checked,
    };
    let tmp = TempDirGuard::new("checked-pipe");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let key = preflight(&d, &r, None).unwrap();
    let p = observation_paths(&d, &r).unwrap();
    let mut child = StdChildGuard(Some(
        cli_command(&d, Some(&r), None, &["daemon", "--checked-child", &key])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    ));
    let owned = child.0.as_mut().unwrap();
    drop(owned.stdout.take());
    let until = std::time::Instant::now() + Duration::from_secs(5);
    // Test-only teardown: this fresh private fixture has exactly one retained child.
    // The launcher itself must never treat discovery as an announcement.
    let ep = loop {
        assert!(owned.try_wait().unwrap().is_none());
        if let Ok(ep) = read_endpoint_checked(&p) {
            break ep;
        }
        assert!(std::time::Instant::now() < until);
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(ep.pid, owned.id());
    let id = ep.instance_id.to_string();
    assert_eq!(
        run_cli_args(&d, Some(&r), None, &["stop", "--expect-instance", &id]).0,
        0
    );
    assert!(await_daemon_exit(&mut child).unwrap().success());
}

#[test]
fn checked_start_busy_timeout_does_not_spawn_or_replace_a_directory() {
    use mnemosyne_platform::{
        DataDirLock,
        paths::{checked, observation_paths},
    };
    let tmp = TempDirGuard::new("checked-busy");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();
    let key = checked::preflight(&d, &r, None).unwrap();
    fs::rename(&r, root.join("original")).unwrap();
    ensure_private_dir(&r).unwrap();
    let id = Uuid::new_v4();
    assert!(checked::acquire(&d, &r, None, &key, id).is_err());
    let p = observation_paths(&d, &r).unwrap();
    assert!(!p.lock_file.exists());
    let lock = DataDirLock::try_acquire(&p.lock_file, id).unwrap();
    let (code, report) = run_cli_args(
        &d,
        Some(&r),
        None,
        &[
            "start",
            "--checked",
            "--expect-instance",
            &id.to_string(),
            "--wait-ms",
            "200",
        ],
    );
    assert_eq!(code, 1);
    assert_eq!(report["reason"], "timeout");
    assert_eq!(report["state"], "unknown");
    assert!(!p.runtime_dir.exists() && !p.db_file.exists());
    drop(lock);
}

#[test]
fn checked_restart_rejects_stale_receipts_and_managed_images() {
    use mnemosyne_platform::{DataDirLock, paths::checked};
    let tmp = TempDirGuard::new("checked-managed");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
    let mut child = foreground_daemon(&d, Some(&r));
    let a = await_ready(&mut child, &d, Some(&r));
    let run = |args: &[&str]| run_cli_args(&d, Some(&r), None, args);
    assert_eq!(run(&["stop", "--expect-instance", &a.to_string()]).0, 0);
    assert!(await_daemon_exit(&mut child).unwrap().success());
    let key = checked::preflight(&d, &r, Some(a)).unwrap();
    write_private_file_atomic(&p.endpoint_file, b"stale").unwrap();
    assert!(checked::acquire(&d, &r, Some(a), &key, Uuid::new_v4()).is_err());
    assert_eq!(fs::read(&p.endpoint_file).unwrap(), b"stale");
    fs::remove_file(&p.endpoint_file).unwrap();
    // Isolated, already stopped synthetic image. Mark the SQLite application_id
    // directly in this fixture without adding an enrollment path.
    let mut bytes = fs::read(&p.db_file).unwrap();
    assert_eq!(&bytes[..16], b"SQLite format 3\0");
    bytes[68..72].copy_from_slice(&0x4d4e5256u32.to_be_bytes());
    fs::write(&p.db_file, &bytes).unwrap();
    let (code, report) = run(&["start", "--checked", "--restart-after", &a.to_string()]);
    assert_eq!(code, 1);
    assert_eq!(report["state"], "child_exited", "{report}");
    assert_eq!(fs::read(&p.db_file).unwrap(), bytes);
    assert!(!p.endpoint_file.exists());
    assert!(DataDirLock::is_unlocked(&p.lock_file));
    // Previous clean receipt alone cannot authorize another launch.
    assert!(checked::preflight(&d, &r, Some(a)).is_err());
}
