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

// This race tests launcher outcomes, not transport EOF. On Darwin anonymous
// pipe creation and marking both ends close-on-exec are separate operations:
// a concurrently spawned launcher can inherit another launcher's capture end,
// which its long-lived child can retain. Command::output would then wait for
// EOF even after the launcher exited, preventing the test from reaching stop.
struct RaceCapture {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl RaceCapture {
    fn spawn(mut cmd: Command, root: &Path, name: &str) -> std::io::Result<Self> {
        let stdout = root.join(format!("{name}.out"));
        let stderr = root.join(format!("{name}.err"));
        let create = |path: &Path| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
        };
        let child = cmd
            .stdin(Stdio::null())
            .stdout(create(&stdout)?)
            .stderr(create(&stderr)?)
            .spawn()?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }

    fn read(path: &Path) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        const MAX: u64 = 64 * 1024;
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX as usize {
            return Err(std::io::Error::other("launcher capture exceeded 64 KiB"));
        }
        Ok(bytes)
    }

    fn finish(&mut self, deadline: std::time::Instant) -> std::io::Result<std::process::Output> {
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(std::process::Output {
                    status,
                    stdout: Self::read(&self.stdout)?,
                    stderr: Self::read(&self.stderr)?,
                });
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "launcher still running at the test collection deadline",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    // Only this directly owned child, never an inferred daemon PID. In a
    // fault path do not replace an EOF hang with an unbounded wait after kill.
    fn terminate(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let _ = self.child.kill();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl Drop for RaceCapture {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[test]
fn checked_start_race_has_one_announced_winner_and_never_adopts_it() {
    use mnemosyne_platform::{paths::observation_paths, read_endpoint_checked};
    use std::time::Instant;

    let tmp = TempDirGuard::new("checked-race");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    ensure_private_dir(&d).unwrap();
    ensure_private_dir(&r).unwrap();

    // Spawn all contenders before waiting for any launcher. The default 5s
    // product deadline is unchanged; a missed collection deadline is a test
    // failure, not an extension or a reason to accept a discovered instance.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut jobs = Vec::new();
    let mut failures = Vec::new();
    for i in 0..4 {
        let command = cli_command(&d, Some(&r), None, &["start", "--checked", "--init-empty"]);
        match RaceCapture::spawn(command, &root, &format!("launcher-{i}")) {
            Ok(job) => jobs.push((i, job)),
            Err(err) => failures.push(format!("launcher {i}: spawn failed: {err}")),
        }
    }
    let mut results = Vec::new();
    for (i, job) in &mut jobs {
        match job.finish(deadline) {
            Ok(out) => match serde_json::from_slice::<Value>(&out.stdout) {
                Ok(report) => results.push((out.status.code().unwrap_or(-1), report)),
                Err(err) => failures.push(format!("launcher {i}: exited with invalid JSON: {err}")),
            },
            Err(err) => failures.push(format!("launcher {i}: {err}")),
        }
    }
    let reaped = jobs.iter_mut().fold(true, |all, (_, job)| {
        let this = job.terminate();
        all && this
    });
    drop(jobs);
    let ids: Vec<_> = results
        .iter()
        .filter_map(|(_, v)| v["instance_id"].as_str())
        .collect();
    let ready = results
        .iter()
        .filter(|(code, v)| *code == 0 && v["state"] == "ready")
        .count();
    let expected_codes = results.iter().all(|(code, v)| match code {
        0 => v["state"] == "ready" && v["instance_id"].is_string(),
        1 => v["state"].is_string() && v["instance_id"].is_null(),
        _ => false,
    });
    let valid = failures.is_empty()
        && reaped
        && results.len() == 4
        && ids.len() == 1
        && ready == 1
        && expected_codes;

    // Discovery is strictly a failure-path teardown mechanism for this fresh,
    // private fixture, never a substitute for a missing launcher announcement.
    // All outcomes are finalized before teardown. If no trustworthy endpoint
    // can be found or stop fails, retain the fixture rather than erase it.
    let stop_id = if valid {
        Some(ids[0].to_owned())
    } else {
        observation_paths(&d, &r)
            .ok()
            .and_then(|p| read_endpoint_checked(&p).ok())
            .map(|ep| ep.instance_id.to_string())
    };
    let stopped = stop_id.is_some_and(|id| {
        let command = cli_command(&d, Some(&r), None, &["stop", "--expect-instance", &id]);
        RaceCapture::spawn(command, &root, "stop")
            .and_then(|mut job| job.finish(Instant::now() + Duration::from_secs(5)))
            .is_ok_and(|out| out.status.success())
    });
    if !stopped || !reaped {
        std::mem::forget(tmp);
    }
    assert!(failures.is_empty(), "{failures:?}; {results:?}");
    assert!(reaped, "a directly owned launcher was not reaped");
    assert_eq!(results.len(), 4, "{results:?}");
    assert_eq!(ids.len(), 1, "{results:?}");
    assert_eq!(ready, 1, "{results:?}");
    assert!(expected_codes, "{results:?}");
    assert!(stopped, "exact instance stop did not complete");
}

#[test]
fn checked_race_capture_is_bounded_with_retained_output_and_stalled_launcher() {
    use std::{io::Write, time::Instant};
    const MARKER: &str = "MNEMOSYNE_TEST_CHECKED_STALLED_LAUNCHER";
    if env::var_os(MARKER).is_some() {
        println!("CAPTURE_WAIT_READY");
        std::io::stdout().flush().unwrap();
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let tmp = TempDirGuard::new("checked-capture-boundary");
    let root = fs::canonicalize(&tmp.0).unwrap();
    let mut command = Command::new(bin_path());
    command.arg("--help");
    let mut exited = RaceCapture::spawn(command, &root, "exited").unwrap();
    // Model a retained output handle held independently of the launcher.
    let retained_writer = fs::OpenOptions::new()
        .append(true)
        .open(&exited.stdout)
        .unwrap();
    let out = exited
        .finish(Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert!(out.status.success() && !out.stdout.is_empty());
    drop(retained_writer);

    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "checked_start::checked_race_capture_is_bounded_with_retained_output_and_stalled_launcher",
            "--nocapture",
        ])
        .env(MARKER, "1");
    let mut stalled = RaceCapture::spawn(command, &root, "stalled").unwrap();
    let ready_by = Instant::now() + Duration::from_secs(5);
    loop {
        let out = RaceCapture::read(&stalled.stdout).unwrap();
        if String::from_utf8_lossy(&out).contains("CAPTURE_WAIT_READY") {
            break;
        }
        assert!(
            Instant::now() < ready_by,
            "stall fixture did not become ready"
        );
        assert!(stalled.child.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(10));
    }
    let timeout = stalled
        .finish(Instant::now() + Duration::from_millis(100))
        .unwrap_err();
    assert_eq!(timeout.kind(), std::io::ErrorKind::TimedOut);
    assert!(stalled.terminate(), "stalled launcher was not reaped");
    assert!(stalled.child.try_wait().unwrap().is_some());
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

#[tokio::test]
async fn checked_restart_after_workspace_removal() {
    for (client, rule) in [
        ("codex", "/.codex/config.toml"),
        ("antigravity", "/.agents/plugins/mnem-w/"),
    ] {
        let tmp = TempDirGuard::new("writer");
        let base = tmp.0.canonicalize().unwrap();
        let data = base.join("data");
        let root = base.join("registered");
        fs::create_dir(&root).unwrap();
        assert!(
            Command::new("git")
                .current_dir(&root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        fs::write(root.join(".git/info/exclude"), format!("{rule}\n")).unwrap();
        let runtime = base.join("runtime");
        ensure_private_dir(&data).unwrap();
        ensure_private_dir(&runtime).unwrap();
        let run = |args: &[&str]| run_cli_args(&data, Some(&runtime), None, args);
        let start = run(&["start", "--checked", "--init-empty"]).1;
        let a_id = start["instance_id"].as_str().unwrap();
        assert_eq!(
            run(&["status", "--summary", "--expect-instance", a_id]).0,
            0
        );
        let admin = |args: &[&str], input: Option<&[u8]>| {
            let mut cmd = vec!["--runtime-dir", runtime.to_str().unwrap()];
            cmd.extend(args);
            write_guard::identity(&data, &cmd, input)
        };
        let id = |args: &[&str]| admin(args, None);
        let p = id(&["create-project", "protected"]);
        let project = p["project_id"].as_str().unwrap();
        let w = id(&["register-workspace", project, root.to_str().unwrap()]);
        let ws = w["workspace_id"].as_str().unwrap();
        let a = id(&["create-agent"]);
        let principal = a["principal_id"].as_str().unwrap();
        id(&["grant", principal, project, "write"]);
        id(&["enable-project-write-protection", project, "--confirm"]);
        let status = || {
            id(&[
                "project-write-protection-status",
                project,
                "--principal-id",
                principal,
            ])
        };
        let s = status();
        let issue = || {
            id(&["issue-credential", principal, "--ttl-seconds", "600"])["credential_id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let c = issue();
        let permit = json!({"project_id":project,"principal_id":principal,"credential_id":c,
        "issue_request_id":Uuid::new_v4(),"expected_auth_version":s["grant"]["auth_version"],
        "expected_write_generation":s["write_generation"],"ttl_ms":720000,
        "run_deadline_ms":s["last_accepted_ms"].as_i64().unwrap()+720000,
        "max_writes":2,"max_bytes_per_write":8192,"max_total_bytes":12288,
        "operations":[{"operation":"memory_write","max_writes":1},{"operation":"session_checkpoint","max_writes":1}]});
        let issued = admin(
            &["issue-project-write-permit"],
            Some(permit.to_string().as_bytes()),
        );

        let config = |action: &str| {
            run(&[
                "workspace-config",
                action,
                "--root",
                root.to_str().unwrap(),
                "--workspace-id",
                ws,
                "--project-id",
                project,
                "--client",
                client,
                "--role",
                "write",
                "--agent-credential",
                &c,
                "--confirm",
            ])
        };
        assert_eq!(config("apply").0, 0);
        let receipt = call_agent(
            &data,
            &runtime,
            &c,
            "memory_write",
            json!({"project_id":project,"kind":"working","idempotency_key":"restart-test","write_generation":s["write_generation"],"content":{"title":"restart","body":"synthetic"}}),
        ).await;
        assert_eq!(receipt["revision"], 1);
        id(&[
            "revoke-project-write-permit",
            project,
            issued["permit_id"].as_str().unwrap(),
        ]);
        let close = |who: &str, cred: &str| {
            id(&["remove-grant", who, project]);
            id(&["revoke-credential", cred]);
        };
        close(principal, &c);
        assert_eq!(config("remove").0, 0);
        assert_eq!(run(&["stop", "--expect-instance", a_id]).0, 0);
        let restart = run(&["start", "--checked", "--restart-after", a_id]).1;
        assert_eq!(restart["state"], "ready", "{client} {restart}");
        let b = restart["instance_id"].as_str().unwrap();
        assert_ne!(b, a_id);
        assert_eq!(run(&["status", "--summary", "--expect-instance", b]).0, 0);
        let reader = id(&["create-agent"]);
        let who = reader["principal_id"].as_str().unwrap();
        assert_ne!(who, principal);
        id(&["grant", who, project, "read"]);
        let issued = id(&["issue-credential", who, "--ttl-seconds", "600"]);
        let cred = issued["credential_id"].as_str().unwrap();
        let read = |name, args| call_agent(&data, &runtime, cred, name, args);
        assert_eq!(
            read("project_context", json!({"project_id":project})).await["scope"],
            "read"
        );
        let got = read(
            "memory_get",
            json!({"project_id":project,"memory_id":receipt["memory_id"],"revision":1}),
        )
        .await;
        assert_eq!(got["content"]["body"], "synthetic");
        assert_eq!(got["source"]["principal_id"], principal);
        assert_eq!(got["current_revision"], 1);
        close(who, cred);
        assert_eq!(run(&["stop", "--expect-instance", b]).0, 0);
        assert!(!data.join("workspace-config-v1.json").exists());
        assert!(!data.join("mnemosyne.db-wal").exists());
        assert!(!data.join("mnemosyne.db-shm").exists());
        assert!(!root.join(".codex/config.toml").exists());
        assert!(!root.join(".agents/plugins/mnem-w").exists());
        let paths = mnemosyne_platform::paths::observation_paths(&data, &runtime).unwrap();
        assert!(!paths.endpoint_file.exists());
        assert!(mnemosyne_platform::DataDirLock::is_unlocked(
            &paths.lock_file
        ));
        assert!(paths.secret_file.exists()); // Ordinary stop preserves the administrator file in the disposable fixture.
    }
}

async fn call_agent(data: &Path, runtime: &Path, cred: &str, name: &str, args: Value) -> Value {
    let mut bridge = TokioCommand::from(cli_command(
        data,
        Some(runtime),
        None,
        &["mcp", "--agent-credential", cred],
    ))
    .kill_on_drop(true)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let mut output = BufReader::new(bridge.stdout.take().unwrap()).lines();
    async fn rpc(
        input: &mut tokio::process::ChildStdin,
        output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        id: u32,
        method: &str,
        payload: Value,
    ) -> Value {
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":payload});
        input
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(6), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["id"], id);
        parsed
    }

    let init=rpc(&mut input,&mut output,1,"initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"restart-test","version":"1"}})).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let out = rpc(
        &mut input,
        &mut output,
        2,
        "tools/call",
        json!({"name":name,"arguments":args}),
    )
    .await;
    drop(input);
    assert!(
        tokio::time::timeout(Duration::from_secs(6), bridge.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    serde_json::from_str(
        out["result"]["content"][0]["text"]
            .as_str()
            .expect("tool response"),
    )
    .unwrap()
}

#[test]
fn checked_restart_metadata_is_fail_closed() {
    use mnemosyne_platform::{fs_sec::open_configuration_lock, paths::checked};
    let tmp = TempDirGuard::new("checked-metadata");
    let root = tmp.0.canonicalize().unwrap();
    let d = root.join("data");
    let r = root.join("runtime");
    let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
    let mut child = foreground_daemon(&d, Some(&r));
    let a = await_ready(&mut child, &d, Some(&r));
    assert_eq!(
        run_cli_args(
            &d,
            Some(&r),
            None,
            &["stop", "--expect-instance", &a.to_string()]
        )
        .0,
        0
    );
    assert!(await_daemon_exit(&mut child).unwrap().success());
    let check = || checked::preflight(&d, &r, Some(a));
    let initial = check().unwrap();
    let binding = d.join(format!("workspace-role-{}.json", "a".repeat(64)));
    let bytes = json!([Uuid::new_v4(), "codex", "read"]).to_string();
    write_private_file_atomic(&binding, bytes.as_bytes()).unwrap();
    assert!(check().is_err());
    fs::remove_file(&binding).unwrap();
    let lock = open_configuration_lock(&d).unwrap();
    lock.try_lock().unwrap();
    assert!(check().is_err());
    drop(lock);
    let lock_only = check().unwrap();
    assert_ne!(initial, lock_only);
    write_private_file_atomic(&binding, bytes.as_bytes()).unwrap();
    let key = check().unwrap();
    assert_ne!(key, lock_only);
    let changed = json!([Uuid::new_v4(), "antigravity", "write"]).to_string();
    fs::write(&binding, changed).unwrap();
    assert_ne!(check().unwrap(), key);
    fs::write(&binding, &bytes).unwrap();
    assert_eq!(check().unwrap(), key);
    write_private_file_atomic(&binding, bytes.as_bytes()).unwrap();
    assert!(checked::acquire(&d, &r, Some(a), &key, Uuid::new_v4()).is_err());
    for name in [
        "workspace-config-v1.json",
        "workspace-role-invalid.json",
        "unknown",
    ] {
        let path = d.join(name);
        write_private_file_atomic(&path, bytes.as_bytes()).unwrap();
        assert!(check().is_err());
        fs::remove_file(path).unwrap();
    }
    for bad in [
        b"[]".as_slice(),
        &vec![0; 257],
        json!([Uuid::new_v4(), "codex", "admin"])
            .to_string()
            .as_bytes(),
    ] {
        write_private_file_atomic(&binding, bad).unwrap();
        assert!(check().is_err());
    }
    write_private_file_atomic(&binding, bytes.as_bytes()).unwrap();
    let link = d.join(format!("workspace-role-{}.json", "b".repeat(64)));
    fs::hard_link(&binding, &link).unwrap();
    assert!(check().is_err());
    fs::remove_file(link).unwrap();
    assert!(check().is_ok());
    fs::write(d.join("workspace-config.lock"), b"unexpected").unwrap();
    assert!(check().is_err());
    assert!(!p.endpoint_file.exists());
}
