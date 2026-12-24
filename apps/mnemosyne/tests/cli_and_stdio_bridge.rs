use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use mnemosyne_bridge::{StdioBridgeConfig, run_stdio_bridge_io};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, ensure_private_dir, resolve_and_prepare_paths,
    write_endpoint_atomic, write_private_file_atomic,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH, ENDPOINT_SCHEMA_VERSION,
    EndpointMetadata, identity::CredentialId,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command as TokioCommand,
};
use uuid::Uuid;

#[path = "support/write_guard.rs"]
mod write_guard;

#[path = "support/readiness.rs"]
mod readiness;
use readiness::await_ready;

#[path = "support/targeted_control.rs"]
mod targeted_control;

#[path = "support/checked_start.rs"]
mod checked_start;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mnemosyne"))
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let p = env::temp_dir().join(format!("mnemosyne-cli-{label}-{}", Uuid::new_v4()));
        ensure_private_dir(&p).expect("create temp dir");
        Self(p)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for i in 0..5_u64 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(15 * (i + 1)));
        }
    }
}

struct StdChildGuard(Option<Child>);
impl Drop for StdChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn run_cli_json(data_dir: &Path, args: &[&str]) -> (i32, Value) {
    run_cli_args(data_dir, None, None, args)
}

fn run_cli_args(
    data_dir: &Path,
    runtime_base: Option<&Path>,
    token: Option<&str>,
    args: &[&str],
) -> (i32, Value) {
    let out = cli_command(data_dir, runtime_base, token, args)
        .output()
        .expect("run mnemosyne cli");
    let code = out.status.code().unwrap_or(-1);
    let parsed = serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null);
    (code, parsed)
}

fn cli_command(
    data_dir: &Path,
    runtime_base: Option<&Path>,
    token: Option<&str>,
    args: &[&str],
) -> Command {
    let mut cmd = Command::new(bin_path());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .arg("--credential-backend")
        .arg("file")
        .arg("--json")
        .args(args);
    if let Some(runtime_base) = runtime_base {
        cmd.arg("--runtime-dir").arg(runtime_base);
    }
    if let Some(token) = token {
        cmd.env(mnemosyne_platform::ENV_AUTH_TOKEN_VAR, token);
    } else {
        cmd.env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
    }
    cmd
}

fn foreground_daemon(data_dir: &Path, runtime_base: Option<&Path>) -> StdChildGuard {
    StdChildGuard(Some(
        cli_command(data_dir, runtime_base, None, &["daemon"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn foreground Daemon"),
    ))
}

#[test]
fn workspace_registration_keeps_worktree_and_path_aliases_separate_from_project_identity() {
    let temp = TempDirGuard::new("workspaces");
    let dir = temp.0.join("data");
    let main = temp.0.join("main");
    let worktree = temp.0.join("linked").join("same-name");
    let unrelated = temp.0.join("unrelated").join("same-name");
    let empty_hooks = temp.0.join("hooks");
    for folder in [&main, worktree.parent().unwrap(), &unrelated, &empty_hooks] {
        fs::create_dir_all(folder).unwrap();
    }
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&main)
            .arg("-c")
            .arg(format!("core.hooksPath={}", empty_hooks.display()))
            .args([
                "-c",
                "user.name=Synthetic",
                "-c",
                "user.email=synthetic@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "synthetic git fixture: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "--quiet"]);
    git(&["commit", "--allow-empty", "--message", "synthetic"]);
    git(&[
        "worktree",
        "add",
        "--detach",
        worktree.to_str().unwrap(),
        "HEAD",
    ]);
    assert!(worktree.join(".git").is_file());

    let mut daemon = foreground_daemon(&dir, None);
    await_ready(&mut daemon, &dir, None);
    let admin = |args: &[&str]| {
        let mut cmd = vec!["identity"];
        cmd.extend(args);
        run_cli_json(&dir, &cmd)
    };
    let (code, a) = admin(&["create-project", "same project name"]);
    assert_eq!(code, 0);
    let (code, b) = admin(&["create-project", "same project name"]);
    assert_eq!(code, 0);
    let a = a["project_id"].as_str().unwrap();
    let b = b["project_id"].as_str().unwrap();
    assert_ne!(a, b);
    let (code, root) = admin(&["register-workspace", a, main.to_str().unwrap()]);
    assert_eq!(code, 0);
    let (code, linked) = admin(&["register-workspace", a, worktree.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert_ne!(root["workspace_id"], linked["workspace_id"]);
    let spelling = worktree.join(".");
    assert_eq!(
        admin(&["register-workspace", a, spelling.to_str().unwrap()]),
        (0, linked.clone())
    );
    assert_eq!(
        admin(&["lookup-workspace", spelling.to_str().unwrap()]),
        (0, linked.clone())
    );
    assert_ne!(
        admin(&["register-workspace", b, spelling.to_str().unwrap()]).0,
        0
    );
    assert_eq!(
        admin(&["register-workspace", b, unrelated.to_str().unwrap()]).0,
        0
    );
    let traversal = main.join("..").join("main");
    assert_ne!(
        admin(&["register-workspace", a, traversal.to_str().unwrap()]).0,
        0
    );
    #[cfg(unix)]
    {
        let alias = temp.0.join("leaf-alias");
        std::os::unix::fs::symlink(&worktree, &alias).unwrap();
        assert_ne!(
            admin(&["lookup-workspace", alias.join(".").to_str().unwrap()]).0,
            0
        );
    }
    #[cfg(windows)]
    {
        let alternate_case = worktree.with_file_name("SAME-NAME");
        assert_eq!(
            admin(&["lookup-workspace", alternate_case.to_str().unwrap()]),
            (0, linked.clone())
        );
        let mounted =
            mnemosyne_platform::windows_path_to_wsl(worktree.to_str().unwrap(), "/mnt", None)
                .unwrap();
        let (code, mapped) = admin(&[
            "register-workspace",
            a,
            &mounted,
            "--wsl-distro",
            "Synthetic",
            "--wsl-mount-root",
            "/mnt",
        ]);
        assert_eq!(code, 0);
        assert_ne!(mapped["workspace_id"], linked["workspace_id"]);
        assert_eq!(mapped["canonical_path"], linked["canonical_path"]);
        assert_ne!(
            admin(&[
                "register-workspace",
                b,
                &mounted,
                "--wsl-distro",
                "Different",
                "--wsl-mount-root",
                "/mnt"
            ])
            .0,
            0
        );
    }
    let linked_id = linked["workspace_id"].as_str().unwrap();
    assert_eq!(admin(&["unbind-workspace", linked_id]).0, 0);
    assert_ne!(
        admin(&["lookup-workspace", spelling.to_str().unwrap()]).0,
        0
    );
    assert_eq!(admin(&["get-project", a]).0, 0);
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
}

#[test]
fn cli_reconciles_issued_agent_credentials_after_restart_without_reissuing() {
    let fixture = TempDirGuard::new("agent-issuance");
    let dir = fixture.0.join("data");
    let mut daemon = foreground_daemon(&dir, None);
    let first_instance = await_ready(&mut daemon, &dir, None);
    let (code, new) = run_cli_json(&dir, &["identity", "create-agent"]);
    assert_eq!(code, 0);
    let principal = new["principal_id"].as_str().unwrap();
    let (code, issued) = run_cli_json(&dir, &["identity", "issue-credential", principal]);
    assert_eq!(code, 0);
    let id = issued["credential_id"].as_str().unwrap();
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());

    let mut daemon = foreground_daemon(&dir, None);
    assert_ne!(await_ready(&mut daemon, &dir, None), first_instance);
    let (status_code, status) = run_cli_json(&dir, &["identity", "agent-issuance-status", id]);
    assert_eq!(status_code, 0);
    assert_eq!(status["state"], "committed");
    assert_eq!(status["principal_id"], principal);
    assert_eq!(status["credential_backend"], "protected_secret_file");
    let (list_code, list) = run_cli_json(&dir, &["identity", "list-agent-issuances", principal]);
    assert_eq!(list_code, 0);
    assert_eq!(list["items"], json!([]));
    let (known_code, known) =
        run_cli_json(&dir, &["identity", "list-agent-credentials", principal]);
    assert_eq!(known_code, 0);
    assert_eq!(known["items"].as_array().unwrap().len(), 1);
    assert_eq!(known["items"][0]["credential_id"], id);

    assert_ne!(
        run_cli_json(&dir, &["identity", "cleanup-agent-issuance", id]).0,
        0
    );
    assert_ne!(
        run_cli_json(
            &dir,
            &["identity", "cleanup-agent-issuance", id, "--confirm"]
        )
        .0,
        0
    );
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let selector = serde_json::from_value(issued["credential_id"].clone()).unwrap();
    let slot = CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, selector);
    assert!(
        slot.load_agent(selector).is_ok(),
        "committed slot must remain intact"
    );
    assert_eq!(
        run_cli_json(&dir, &["identity", "revoke-credential", id]).0,
        0
    );
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_stdio_pins_credential_across_reconnect_revocation_and_slot_replacement() {
    let temp = TempDirGuard::new("agent-stdio");
    let dir = temp.0.join("data");
    let cwd = temp.0.join("workspace-b");
    fs::create_dir(&cwd).unwrap();
    let mut daemon = foreground_daemon(&dir, None);
    let first = await_ready(&mut daemon, &dir, None);
    let admin = |args: &[&str]| {
        let mut cmd = vec!["identity"];
        cmd.extend(args);
        let (code, output) = run_cli_json(&dir, &cmd);
        assert_eq!(code, 0, "{args:?}: {output}");
        output
    };
    let a = admin(&["create-project", "a"]);
    let b = admin(&["create-project", "b"]);
    let a = a["project_id"].as_str().unwrap();
    let b = b["project_id"].as_str().unwrap();
    let alice = admin(&["create-agent"]);
    let bob = admin(&["create-agent"]);
    let alice_id = alice["principal_id"].as_str().unwrap();
    let bob_id = bob["principal_id"].as_str().unwrap();
    admin(&["grant", alice_id, a, "read"]);
    admin(&["grant", bob_id, b, "write"]);
    admin(&["register-workspace", b, cwd.to_str().unwrap()]);
    let alice_credential = admin(&["issue-credential", alice_id]);
    let bob_credential = admin(&["issue-credential", bob_id]);
    let alice_selector = alice_credential["credential_id"].as_str().unwrap();
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let a_id: CredentialId =
        serde_json::from_value(alice_credential["credential_id"].clone()).unwrap();
    let b_id: CredentialId =
        serde_json::from_value(bob_credential["credential_id"].clone()).unwrap();
    let a_store = CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, a_id);
    let b_store = CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, b_id);
    let admin_token = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
        .load(None)
        .unwrap()
        .0;
    let omitted = cli_command(&dir, None, Some(admin_token.as_hex_str()), &["mcp"])
        .output()
        .unwrap();
    assert!(!omitted.status.success());
    assert!(omitted.stdout.is_empty());

    let mut bridge = TokioCommand::from(cli_command(
        &dir,
        None,
        Some(admin_token.as_hex_str()),
        &["mcp", "--agent-credential", alice_selector],
    ))
    .current_dir(&cwd)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    let mut output = BufReader::new(bridge.stdout.take().unwrap()).lines();
    async fn rpc(
        input: &mut tokio::process::ChildStdin,
        output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        id: u32,
        method: &str,
        params: Value,
    ) -> Value {
        let frame = format!(
            "{}\n",
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
        );
        input.write_all(frame.as_bytes()).await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(6), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(result["id"], id);
        result
    }
    let init = rpc(
        &mut input,
        &mut output,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name":"phase1c1-agent-stdio", "version":"1"}
        }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let discover = |args| json!({"name":"project_list","arguments":args});
    let decoded = |body: &Value| -> Value {
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    // The bridge runs in B, but its selector belongs to Alice, who can only read A.
    let found = rpc(
        &mut input,
        &mut output,
        20,
        "tools/call",
        discover(json!({})),
    )
    .await;
    assert_eq!(
        decoded(&found),
        json!({"items":[{"project_id":a,"name":"a"}],"next_after_project_id":null})
    );
    let invalid = rpc(
        &mut input,
        &mut output,
        21,
        "tools/call",
        discover(json!({"principal_id":bob_id})),
    )
    .await;
    assert_eq!(invalid["result"]["isError"], true);
    let other = admin(&["create-project", "a"]);
    let other_id = other["project_id"].as_str().unwrap();
    admin(&["grant", alice_id, other_id, "read"]);
    let (first_project, last_project) = if a < other_id {
        (a, other_id)
    } else {
        (other_id, a)
    };
    let head = rpc(
        &mut input,
        &mut output,
        24,
        "tools/call",
        discover(json!({"limit":1})),
    )
    .await;
    assert_eq!(
        decoded(&head),
        json!({"items":[{"project_id":first_project,"name":"a"}],"next_after_project_id":first_project})
    );
    let tail = rpc(
        &mut input,
        &mut output,
        25,
        "tools/call",
        discover(json!({"after_project_id":first_project})),
    )
    .await;
    assert_eq!(
        decoded(&tail),
        json!({"items":[{"project_id":last_project,"name":"a"}],"next_after_project_id":null})
    );
    admin(&["remove-grant", alice_id, other_id]);
    admin(&["remove-grant", alice_id, a]);
    let none = rpc(
        &mut input,
        &mut output,
        22,
        "tools/call",
        discover(json!({})),
    )
    .await;
    assert_eq!(
        decoded(&none),
        json!({"items":[],"next_after_project_id":null})
    );
    admin(&["grant", alice_id, a, "read"]);
    let read = |project| json!({"name":"project_context", "arguments":{"project_id":project}});
    let result = rpc(&mut input, &mut output, 2, "tools/call", read(a)).await;
    let text: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["principal_id"], alice_id);
    let denied = rpc(&mut input, &mut output, 3, "tools/call", read(b)).await;
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN")
    );
    let denied = rpc(
        &mut input,
        &mut output,
        4,
        "tools/call",
        json!({"name":"project_check_write", "arguments":{"project_id":a}}),
    )
    .await;
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN")
    );

    let memory = json!({"name":"memory_write","arguments":{
        "project_id":a, "idempotency_key":"stdio-write","kind":"working",
        "content":{"title":"stdio synthetic","body":"line 1\nline 2","tags":["stdio"]}
    }});
    let blocked = rpc(&mut input, &mut output, 7, "tools/call", memory.clone()).await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN")
    );
    admin(&["grant", alice_id, a, "write"]);
    let saved = rpc(&mut input, &mut output, 8, "tools/call", memory.clone()).await;
    let receipt: Value =
        serde_json::from_str(saved["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["revision"], 1);
    let patch = |key| {
        json!({"name":"memory_update", "arguments":{
            "project_id":a,"memory_id":receipt["memory_id"],"expected_revision":1,
            "idempotency_key":key,"patch":{"body":"new"},"reason":"synthetic change"
        }})
    };
    let update = rpc(&mut input, &mut output, 9, "tools/call", patch("update")).await;
    let updated: Value =
        serde_json::from_str(update["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(updated["revision"], 2);
    let found = rpc(
        &mut input,
        &mut output,
        15,
        "tools/call",
        json!({"name":"memory_search","arguments":{"project_id":a,"query":"stdio","limit":1}}),
    )
    .await;
    let search: Value =
        serde_json::from_str(found["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(search["items"][0]["memory_id"], receipt["memory_id"]);
    assert_eq!(search["items"][0]["source"]["revision"], 2);

    let conflict = rpc(
        &mut input,
        &mut output,
        10,
        "tools/call",
        patch("different-key"),
    )
    .await;
    assert_eq!(conflict["error"]["data"]["current_revision"], 2);

    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
    let mut daemon = foreground_daemon(&dir, None);
    assert_ne!(first, await_ready(&mut daemon, &dir, None));
    let replay = rpc(&mut input, &mut output, 11, "tools/call", memory).await;
    let replayed: Value =
        serde_json::from_str(replay["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(replayed, receipt);
    let denied_memory = rpc(
        &mut input,
        &mut output,
        12,
        "tools/call",
        json!({
            "name":"memory_get", "arguments":{"project_id":b, "memory_id":receipt["memory_id"]}
        }),
    )
    .await;
    assert!(
        denied_memory["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN")
    );
    let result = rpc(&mut input, &mut output, 5, "tools/call", read(a)).await;
    let text: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["principal_id"], alice_id);
    admin(&["revoke-credential", alice_selector]);
    let b_token = b_store.load_agent(b_id).unwrap();
    write_private_file_atomic(a_store.secret_file_path(), b_token.as_hex_str().as_bytes()).unwrap();
    let denied = rpc(&mut input, &mut output, 6, "tools/call", read(b)).await;
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("UNAUTHENTICATED")
    );
    let revoked = rpc(
        &mut input,
        &mut output,
        23,
        "tools/call",
        discover(json!({})),
    )
    .await;
    assert!(
        revoked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("UNAUTHENTICATED")
    );
    assert!(a_store.load_agent(a_id).is_err());
    assert_eq!(run_cli_json(&dir, &["status"]).0, 0);
    drop(input);
    let bridge = tokio::time::timeout(Duration::from_secs(5), bridge.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(bridge.status.success());
    assert!(bridge.stderr.is_empty());
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
}

fn await_daemon_exit(child: &mut StdChildGuard) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
            return Some(status);
        }
        thread::sleep(Duration::from_millis(25));
    }
    None
}

#[test]
fn cli_revoke_shuts_down_checkpoints_and_allows_restart() {
    let temp = TempDirGuard::new("revoke-and-stop");
    let dir = temp.0.join("data");
    let mut daemon = foreground_daemon(&dir, None);
    let instance = await_ready(&mut daemon, &dir, None);
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let mut wal = paths.db_file.clone().into_os_string();
    wal.push("-wal");
    let wal = PathBuf::from(wal);
    assert!(
        fs::metadata(&wal).unwrap().len() > 0,
        "boot committed to WAL"
    );

    assert_eq!(run_cli_json(&dir, &["token", "revoke"]).0, 0);
    let exited = await_daemon_exit(&mut daemon);
    assert!(
        exited.is_some_and(|status| status.success()),
        "revoked Daemon did not stop cleanly; CLI stop exit code: {}",
        run_cli_json(&dir, &["stop"]).0
    );
    assert!(
        mnemosyne_platform::read_shutdown_outcome(&paths, instance)
            .unwrap()
            .failures
            .is_empty()
    );
    assert!(mnemosyne_platform::DataDirLock::is_unlocked(
        &paths.lock_file
    ));
    assert!(!paths.endpoint_file.exists());
    assert!(!paths.secret_file.exists());
    match fs::metadata(&wal) {
        Ok(meta) => assert_eq!(meta.len(), 0, "WAL was checkpointed"),
        Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::NotFound),
    }
    let (code, status) = run_cli_json(&dir, &["stop"]);
    assert_eq!((code, status["status"].as_str()), (0, Some("not_running")));

    let (start_code, started) = run_cli_json(&dir, &["start"]);
    let (stop_code, _) = run_cli_json(&dir, &["stop"]);
    assert_eq!(start_code, 0);
    assert_ne!(started["status"]["instance_id"], json!(instance));
    assert_eq!(stop_code, 0);
}

#[cfg(windows)]
#[test]
fn cli_partial_revoke_still_stops_and_replaces_the_old_credential_on_restart() {
    use std::os::windows::fs::OpenOptionsExt;

    let temp = TempDirGuard::new("revoke-partial");
    let dir = temp.0.join("data");
    let mut daemon = foreground_daemon(&dir, None);
    let instance = await_ready(&mut daemon, &dir, None);
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    let old_token = fs::read(&paths.secret_file).unwrap();
    // The CLI can read the credential while Windows refuses to delete the file.
    const FILE_SHARE_READ: u32 = 1;
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&paths.secret_file)
        .unwrap();
    let result = cli_command(&dir, None, None, &["token", "revoke"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("backend deletion failed"));
    assert!(await_daemon_exit(&mut daemon).unwrap().success());
    assert!(
        mnemosyne_platform::read_shutdown_outcome(&paths, instance)
            .unwrap()
            .failures
            .is_empty()
    );
    assert!(mnemosyne_platform::DataDirLock::is_unlocked(
        &paths.lock_file
    ));
    assert!(paths.secret_file.is_file());
    drop(held);

    let (start_code, _) = run_cli_json(&dir, &["start"]);
    let new_token = fs::read(&paths.secret_file);
    let (stop_code, _) = run_cli_json(&dir, &["stop"]);
    assert_eq!(start_code, 0);
    assert!(
        old_token != new_token.unwrap(),
        "restart reused the revoked credential"
    );
    assert_eq!(stop_code, 0);
}

#[test]
fn cli_start_recovers_unparseable_discovery_without_touching_neighbor() {
    let temp = TempDirGuard::new("damaged-discovery");
    let dir = temp.0.join("data");
    let neighbor_dir = temp.0.join("neighbor");
    let runtime = temp.0.join("runtime");
    let paths = resolve_and_prepare_paths(Some(&dir), Some(&runtime)).unwrap();
    let neighbor_paths = resolve_and_prepare_paths(Some(&neighbor_dir), Some(&runtime)).unwrap();
    let mut neighbor = foreground_daemon(&neighbor_dir, Some(&runtime));
    let neighbor_id = await_ready(&mut neighbor, &neighbor_dir, Some(&runtime));
    let neighbor_record = fs::read(&neighbor_paths.endpoint_file).unwrap();

    let oversized = vec![b'!'; 8 * 1024 + 1];
    for corrupt in [
        b"{\"schema_version\":2,\"instance_id\":".as_slice(),
        b"not JSON at all".as_slice(),
        &[0xff, 0x00],
        oversized.as_slice(),
    ] {
        mnemosyne_platform::write_private_file_atomic(&paths.endpoint_file, corrupt).unwrap();
        let mut daemon = foreground_daemon(&dir, Some(&runtime));
        let instance = await_ready(&mut daemon, &dir, Some(&runtime));
        assert_eq!(
            mnemosyne_platform::read_endpoint_checked(&paths)
                .unwrap()
                .instance_id,
            instance
        );
        assert!(fs::read_dir(&paths.runtime_dir).unwrap().any(|entry| {
            let entry = entry.unwrap();
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("endpoint.corrupt-")
                && fs::read(entry.path()).unwrap() == corrupt
        }));
        let repaired = fs::read(&paths.endpoint_file).unwrap();
        mnemosyne_platform::write_private_file_atomic(&paths.endpoint_file, corrupt).unwrap();
        let mut competitor = foreground_daemon(&dir, Some(&runtime));
        assert_eq!(await_daemon_exit(&mut competitor).unwrap().code(), Some(4));
        assert_eq!(fs::read(&paths.endpoint_file).unwrap(), corrupt);
        mnemosyne_platform::write_private_file_atomic(&paths.endpoint_file, &repaired).unwrap();
        assert_eq!(
            fs::read(&neighbor_paths.endpoint_file).unwrap(),
            neighbor_record
        );
        assert_eq!(run_cli_args(&dir, Some(&runtime), None, &["stop"]).0, 0);
        assert!(await_daemon_exit(&mut daemon).unwrap().success());
    }

    for refused in [
        neighbor_record.as_slice(),
        b"{\"schema_version\":99}",
        br#"{"schema_version":2,"control_protocol_version":"99.0","instance_id":false}"#,
    ] {
        mnemosyne_platform::write_private_file_atomic(&paths.endpoint_file, refused).unwrap();
        let mut foreign = foreground_daemon(&dir, Some(&runtime));
        assert_eq!(await_daemon_exit(&mut foreign).unwrap().code(), Some(7));
        assert_eq!(fs::read(&paths.endpoint_file).unwrap(), refused);
    }
    assert_eq!(
        run_cli_args(&neighbor_dir, Some(&runtime), None, &["status"]).1["status"]["instance_id"],
        json!(neighbor_id)
    );
    assert_eq!(
        run_cli_args(&neighbor_dir, Some(&runtime), None, &["stop"]).0,
        0
    );
    assert!(await_daemon_exit(&mut neighbor).unwrap().success());
}

#[test]
fn cli_concurrent_startup_race_forcible_kill_stale_endpoint_and_recovery() {
    let temp = TempDirGuard::new("start-race");
    let data_dir = temp.0.join("shared_data");
    let neighbor_dir = temp.0.join("neighbor_data");
    let runtime_base = temp.0.join("shared_runtime");
    ensure_private_dir(&runtime_base).unwrap();
    let run = |args: &[&str]| run_cli_args(&data_dir, Some(&runtime_base), None, args);
    let neighbor = |args: &[&str]| run_cli_args(&neighbor_dir, Some(&runtime_base), None, args);

    // 1. Fire 4 concurrent `mnemosyne start` processes racing on the same data_dir
    let mut racers = Vec::new();
    for _ in 0..4 {
        let d = data_dir.clone();
        let base = runtime_base.clone();
        racers.push(thread::spawn(move || {
            run_cli_args(&d, Some(&base), None, &["start"])
        }));
    }
    let mut observed_instances = Vec::new();
    for r in racers {
        let (code, body) = r.join().expect("join racer");
        assert_eq!(code, 0, "concurrent mnemosyne start must succeed: {body}");
        let inst = body["status"]["instance_id"]
            .as_str()
            .expect("instance_id present")
            .to_owned();
        observed_instances.push(inst);
    }
    let winner_id = observed_instances[0].clone();
    for inst in &observed_instances {
        assert_eq!(
            inst, &winner_id,
            "all concurrent start callers must converge on the single lock-winning daemon"
        );
    }

    // 2. Doctor reports healthy private directories & running daemon
    let (doc_code, doc_body) = run(&["doctor"]);
    assert_eq!(doc_code, 0);
    assert_eq!(doc_body["data_dir_private"], Value::Bool(true));
    assert_eq!(doc_body["runtime_dir_private"], Value::Bool(true));
    assert_eq!(
        doc_body["daemon_state"],
        Value::String("running".to_owned())
    );

    // 3. Stop cleanly, then spawn foreground `daemon` directly so we can forcibly kill it (`SIGKILL`/`TerminateProcess`)
    let (stop_code, _) = run(&["stop"]);
    assert_eq!(stop_code, 0);
    let (neighbor_code, neighbor_before) = neighbor(&["start"]);
    assert_eq!(neighbor_code, 0);
    let neighbor_instance = neighbor_before["status"]["instance_id"].clone();

    let mut fg_guard = foreground_daemon(&data_dir, Some(&runtime_base));
    let killed_instance_id = await_ready(&mut fg_guard, &data_dir, Some(&runtime_base)).to_string();
    assert!(
        !killed_instance_id.is_empty(),
        "foreground daemon did not become ready"
    );

    // Forcibly kill daemon so `endpoint.json` remains stale on disk and OS kernel releases `daemon.lock`
    let victim = fg_guard.0.as_mut().expect("take daemon child");
    victim.kill().expect("forcibly kill daemon");
    let _ = victim.wait();

    // `status` must detect `stale_endpoint`
    let (stale_code, stale_body) = run(&["status"]);
    assert_ne!(stale_code, 0);
    assert_eq!(
        stale_body["state"],
        Value::String("stale_endpoint".to_owned())
    );

    // `start` must acquire released OS lock, safely overwrite stale endpoint, and report recovered_stale_instance
    let (rec_code, rec_body) = run(&["start"]);
    assert_eq!(rec_code, 0);
    assert_eq!(
        rec_body["status"]["recovered_stale_instance"].as_str(),
        Some(killed_instance_id.as_str())
    );
    assert_ne!(
        rec_body["status"]["instance_id"].as_str(),
        Some(killed_instance_id.as_str())
    );

    let (final_stop, _) = run(&["stop"]);
    assert_eq!(final_stop, 0);
    let (neighbor_code, neighbor_after) = neighbor(&["status"]);
    assert_eq!(neighbor_code, 0);
    assert_eq!(neighbor_after["status"]["instance_id"], neighbor_instance);
    assert_eq!(neighbor(&["stop"]).0, 0);
}

#[test]
fn cli_stop_and_revoke_require_the_shutdown_receipt_even_after_lock_release() {
    for command in [&["stop"][..], &["token", "revoke"][..]] {
        let temp = TempDirGuard::new("shutdown-receipt");
        let dir = temp.0.join("data");
        assert_eq!(run_cli_json(&dir, &["start"]).0, 0);
        let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
        fs::create_dir(paths.runtime_dir.join("shutdown.json")).unwrap();
        let (code, _) = run_cli_json(&dir, command);
        assert_ne!(code, 0);
        assert!(mnemosyne_platform::DataDirLock::is_unlocked(
            &paths.lock_file
        ));
        assert!(!paths.endpoint_file.exists());
    }
}

#[test]
fn environment_credentials_are_caller_managed_and_not_written_to_the_backend() {
    let temp = TempDirGuard::new("env-credential");
    let dir = temp.0.join("data");
    let first = mnemosyne_platform::SecretToken::generate().unwrap();
    let next = mnemosyne_platform::SecretToken::generate().unwrap();
    let cli = |token: &str, args: &[&str]| run_cli_args(&dir, None, Some(token), args);
    let (code, before) = cli(first.as_hex_str(), &["start"]);
    assert_eq!(code, 0);
    assert_eq!(before["status"]["credential_backend"], "env_override");
    assert_eq!(
        before["status"]["capabilities"]["credential_rotation"],
        false
    );
    assert_ne!(cli(first.as_hex_str(), &["token", "rotate"]).0, 0);
    assert_ne!(cli(first.as_hex_str(), &["token", "revoke"]).0, 0);
    assert_eq!(cli(first.as_hex_str(), &["status"]).0, 0);
    let paths = resolve_and_prepare_paths(Some(&dir), None).unwrap();
    assert!(!paths.secret_file.exists());
    assert_eq!(cli(first.as_hex_str(), &["stop"]).0, 0);
    assert_eq!(cli(next.as_hex_str(), &["start"]).0, 0);
    assert_ne!(cli(first.as_hex_str(), &["status"]).0, 0);
    assert_eq!(cli(next.as_hex_str(), &["stop"]).0, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_thin_bridge_protocol_integrity_token_rotation_daemon_restart_and_eof() {
    let temp = TempDirGuard::new("stdio-bridge");
    let data_dir = temp.0.join("d");

    // 1. Start Daemon #1
    let (c1, b1) = run_cli_json(&data_dir, &["start"]);
    assert_eq!(c1, 0);
    let inst_1 = b1["status"]["instance_id"]
        .as_str()
        .expect("inst_1")
        .to_owned();

    // 2. Spawn `mnemosyne mcp` thin bridge subprocess
    let mut bridge = TokioCommand::new(bin_path())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--credential-backend")
        .arg("file")
        .arg("mcp")
        .arg("--admin-probe")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn mnemosyne mcp");

    let mut bridge_stdin = bridge.stdin.take().expect("bridge stdin");
    let bridge_stdout = bridge.stdout.take().expect("bridge stdout");
    let mut lines = BufReader::new(bridge_stdout).lines();

    async fn send_rpc(
        stdin: &mut tokio::process::ChildStdin,
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        msg: Value,
        expect_reply: bool,
    ) -> Option<Value> {
        let mut raw = serde_json::to_string(&msg).expect("json");
        raw.push('\n');
        stdin.write_all(raw.as_bytes()).await.expect("write stdin");
        stdin.flush().await.expect("flush stdin");
        if !expect_reply {
            return None;
        }
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("stdout line timeout")
            .expect("stdout read io")
            .expect("unexpected EOF on bridge stdout");
        // Assert EVERY line on stdout is pure JSON-RPC 2.0 (zero log pollution on stdout!)
        let parsed: Value =
            serde_json::from_str(&line).expect("stdout emitted non-JSON protocol pollution");
        assert_eq!(parsed["jsonrpc"], Value::String("2.0".to_owned()));
        Some(parsed)
    }

    // Initialize + notifications/initialized + tools/list + tools/call(daemon_health)
    let init_res = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "phase1b-stdio-test", "version": "1.0" }
            }
        }),
        true,
    )
    .await
    .expect("init reply");
    assert_eq!(init_res["result"]["protocolVersion"], "2025-11-25");

    let _ = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        false,
    )
    .await;

    let list_res = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        true,
    )
    .await
    .expect("tools/list reply");
    let tool_names: Vec<&str> = list_res["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "daemon_health",
            "memory_archive",
            "memory_get",
            "memory_history",
            "memory_list",
            "memory_reactivate",
            "memory_search",
            "memory_soft_delete",
            "memory_update",
            "memory_write",
            "project_check_write",
            "project_context",
            "project_list",
            "session_checkpoint"
        ]
    );

    let call_1 = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call_1");
    let health_1: Value = serde_json::from_str(
        call_1["result"]["content"][0]["text"]
            .as_str()
            .expect("health text"),
    )
    .expect("parse health_1");
    assert_eq!(health_1["instance_id"].as_str(), Some(inst_1.as_str()));
    assert_eq!(health_1["credential_generation"].as_u64(), Some(1));

    // 3. Rotate token while `mnemosyne mcp` stays open -> bridge catches 401 once, reloads token, succeeds!
    let (rot_code, _) = run_cli_json(&data_dir, &["token", "rotate"]);
    assert_eq!(rot_code, 0);

    let call_after_rot = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call after token rotate");
    let health_rot: Value = serde_json::from_str(
        call_after_rot["result"]["content"][0]["text"]
            .as_str()
            .expect("health_rot text"),
    )
    .expect("parse health_rot");
    assert_eq!(health_rot["instance_id"].as_str(), Some(inst_1.as_str()));
    assert_eq!(health_rot["credential_generation"].as_u64(), Some(2));

    // 4. Restart Daemon onto a brand-new port & instance_id while `mnemosyne mcp` stays open!
    assert_eq!(run_cli_json(&data_dir, &["stop"]).0, 0);
    let (c2, b2) = run_cli_json(&data_dir, &["start"]);
    assert_eq!(c2, 0);
    let inst_2 = b2["status"]["instance_id"]
        .as_str()
        .expect("inst_2")
        .to_owned();
    assert_ne!(inst_1, inst_2);

    let call_after_restart = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "daemon_health", "arguments": {} }
        }),
        true,
    )
    .await
    .expect("call after daemon restart");
    let health_2: Value = serde_json::from_str(
        call_after_restart["result"]["content"][0]["text"]
            .as_str()
            .expect("health_2 text"),
    )
    .expect("parse health_2");
    assert_eq!(
        health_2["instance_id"].as_str(),
        Some(inst_2.as_str()),
        "thin bridge must transparently discover restarted daemon and re-handshake"
    );

    // 5. Stop Daemon #2, write incompatible major version 2.0 endpoint, verify fast-fail UNSUPPORTED
    assert_eq!(run_cli_json(&data_dir, &["stop"]).0, 0);
    let paths = resolve_and_prepare_paths(Some(&data_dir), None).expect("paths");
    let future_ep = json!({
        "schema_version": ENDPOINT_SCHEMA_VERSION,
        "control_protocol_version": "2.0",
        "instance_id": Uuid::new_v4(),
        "data_dir_id": paths.data_dir_id,
        "pid": 1,
        "http_addr": "127.0.0.1:49999",
        "mcp_path": "/mcp",
        "control_path": "/control/v1",
        "started_at_unix_ms": 1,
        "credential_backend": "protected_secret_file",
        "credential_generation": 1
    });
    mnemosyne_platform::write_private_file_atomic(
        &paths.endpoint_file,
        serde_json::to_vec(&future_ep).expect("json").as_slice(),
    )
    .expect("write v2.0 endpoint");

    let ver_err = send_rpc(
        &mut bridge_stdin,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/list", "params": {} }),
        true,
    )
    .await
    .expect("version mismatch reply");
    assert_eq!(ver_err["error"]["code"].as_i64(), Some(-32003));
    assert!(
        ver_err["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("UNSUPPORTED")
    );

    // 6. Close stdin -> `mnemosyne mcp` must exit cleanly with status 0!
    drop(bridge_stdin);
    let exit_status = tokio::time::timeout(Duration::from_secs(3), bridge.wait())
        .await
        .expect("bridge exit timeout")
        .expect("bridge wait");
    assert!(exit_status.success(), "bridge must exit 0 on stdin EOF");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_bridge_never_replays_in_flight_tools_call_and_supports_cancellation() {
    let temp = TempDirGuard::new("no-replay");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("d")), None).expect("paths");
    let creds = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (_, backend) = creds.initialize_or_rotate(true).expect("init token");

    // Mock upstream HTTP server that counts received `tools/call` requests and drops mid-flight
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = listener.local_addr().expect("mock addr");

    let ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
        instance_id: Uuid::new_v4(),
        data_dir_id: paths.data_dir_id.clone(),
        pid: std::process::id(),
        http_addr: mock_addr,
        mcp_path: DEFAULT_MCP_PATH.to_owned(),
        control_path: DEFAULT_CONTROL_PATH.to_owned(),
        started_at_unix_ms: 1,
        credential_backend: backend,
        credential_generation: 1,
        credential_revoked: false,
    };
    write_endpoint_atomic(&paths, &ep).expect("write endpoint");

    let tools_call_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&tools_call_hits);
    let stalled = Arc::new(tokio::sync::Notify::new());
    let disconnected = Arc::new(tokio::sync::Notify::new());
    let server_stalled = stalled.clone();
    let server_disconnected = disconnected.clone();

    let mock_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&hits_clone);
            let stalled = server_stalled.clone();
            let disconnected = server_disconnected.clone();
            tokio::spawn(async move {
                let mut request = Vec::with_capacity(8192);
                let req_str = loop {
                    if request.len() == request.capacity() {
                        return;
                    }
                    match sock.read_buf(&mut request).await {
                        Ok(n) if n > 0 => {}
                        _ => return,
                    }
                    let text = String::from_utf8_lossy(&request);
                    if let Some((headers, body)) = text.split_once("\r\n\r\n")
                        && let Some(length) = headers.lines().find_map(|line| {
                            let (header, value) = line.split_once(':')?;
                            header
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        && body.len() >= length
                    {
                        break text;
                    }
                };
                if req_str.contains("\"tools/call\"") {
                    let prev = counter.fetch_add(1, Ordering::AcqRel);
                    if prev == 0 {
                        // First tools/call: drop socket mid-execution AFTER receiving bytes!
                        drop(sock);
                    } else {
                        stalled.notify_one();
                        let mut drain = Vec::new();
                        let _ = sock.read_to_end(&mut drain).await;
                        disconnected.notify_one();
                    }
                } else if req_str.contains("\"ping\"") || req_str.contains("\"initialize\"") {
                    let body = if req_str.contains("\"ping\"") {
                        r#"{"jsonrpc":"2.0","id":99,"result":{}}"#
                    } else {
                        r#"{"jsonrpc":"2.0","id":49,"result":{"serverInfo":{"name":"mock","version":"1.0"}}}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let (mut client_write, bridge_read) = tokio::io::duplex(16 * 1024);
    let (bridge_write, client_read) = tokio::io::duplex(16 * 1024);

    let mut cfg = StdioBridgeConfig::admin_probe(paths, CredentialPolicy::ProtectedFileOnly);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.max_reconnect_attempts = 3;

    let bridge_task =
        tokio::spawn(async move { run_stdio_bridge_io(bridge_read, bridge_write, cfg).await });
    let mut out_lines = BufReader::new(client_read).lines();

    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":49,\"method\":\"initialize\"}\n")
        .await
        .unwrap();
    let malformed_init = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let init_error: Value = serde_json::from_str(&malformed_init).unwrap();
    assert_eq!(init_error["id"], 49);
    assert_eq!(init_error["error"]["code"], -32603);

    // 1. Send `tools/call` (id=50) -> mock server drops connection AFTER receiving request bytes.
    // Bridge MUST return error immediately and MUST NOT replay `tools/call` (hits == 1, NOT 4!).
    let call_msg = json!({
        "jsonrpc": "2.0",
        "id": 50,
        "method": "tools/call",
        "params": { "name": "mutating_tool", "arguments": {} }
    })
    .to_string()
        + "\n";
    client_write
        .write_all(call_msg.as_bytes())
        .await
        .expect("write id=50");

    let err_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
        .await
        .expect("timeout")
        .expect("io")
        .expect("line");
    let err_json: Value = serde_json::from_str(&err_line).expect("json");
    assert_eq!(err_json["id"], 50);
    assert!(
        err_json["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not auto-replayed")
    );
    assert_eq!(
        tools_call_hits.load(Ordering::Acquire),
        1,
        "mutating tools/call must NEVER be auto-replayed after transmission"
    );

    // 2. Send stalling `tools/call` (id=88), immediately cancel via `notifications/cancelled`,
    // then send `ping` (id=99) and close stdin -> must complete quickly without waiting 5s!
    let stall_msg = json!({
        "jsonrpc": "2.0",
        "id": 88,
        "method": "tools/call",
        "params": { "name": "slow_tool", "arguments": {} }
    })
    .to_string()
        + "\n";
    let cancel_msg = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 88 }
    })
    .to_string()
        + "\n";
    let ping_msg = json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }).to_string() + "\n";

    client_write
        .write_all(stall_msg.as_bytes())
        .await
        .expect("write stall");
    tokio::time::timeout(Duration::from_secs(1), stalled.notified())
        .await
        .expect("request sent");
    client_write
        .write_all(stall_msg.as_bytes())
        .await
        .expect("send duplicate ID");
    let duplicate = tokio::time::timeout(Duration::from_secs(1), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let duplicate: Value = serde_json::from_str(&duplicate).unwrap();
    assert_eq!(duplicate["id"], Value::Null);
    assert!(
        duplicate["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already in use")
    );
    assert_eq!(tools_call_hits.load(Ordering::Acquire), 2);
    client_write
        .write_all(cancel_msg.as_bytes())
        .await
        .expect("write cancel");
    tokio::time::timeout(Duration::from_secs(1), disconnected.notified())
        .await
        .expect("cancellation must close the upstream socket before its request deadline");
    client_write
        .write_all(ping_msg.as_bytes())
        .await
        .expect("write ping");

    let ping_line = tokio::time::timeout(Duration::from_secs(1), out_lines.next_line())
        .await
        .expect("cancelled request must not block subsequent frames")
        .expect("io")
        .expect("ping reply");
    let ping_json: Value = serde_json::from_str(&ping_line).expect("json");
    assert_eq!(ping_json["id"], 99);

    drop(client_write);
    tokio::time::timeout(Duration::from_secs(1), bridge_task)
        .await
        .expect("bridge exits promptly after cancel + EOF")
        .expect("join")
        .expect("bridge ok");
    mock_server.abort();
}

#[tokio::test]
async fn stdio_reports_oversize_before_newline_and_eof_can_interrupt_output_backpressure() {
    let temp = TempDirGuard::new("frame-budget");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let mut cfg = StdioBridgeConfig::admin_probe(paths, CredentialPolicy::ProtectedFileOnly);
    cfg.max_frame_bytes = 64;
    let (mut stdin, reader) = tokio::io::duplex(256);
    let (writer, mut stdout) = tokio::io::duplex(1);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));

    stdin.write_all(&[b'x'; 65]).await.unwrap();
    let mut first_byte = [0; 1];
    tokio::time::timeout(Duration::from_secs(1), stdout.read_exact(&mut first_byte))
        .await
        .expect("oversized frame must be detected without waiting for newline")
        .unwrap();
    assert_eq!(first_byte, [b'{']);
    // Do not drain the error response. EOF must still stop the bridge.
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn stdio_closes_when_the_output_queue_saturates() {
    let temp = TempDirGuard::new("stdout-cap");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let cfg = StdioBridgeConfig::admin_probe(paths, CredentialPolicy::ProtectedFileOnly);
    let (mut stdin, reader) = tokio::io::duplex(256);
    let (writer, _unread_stdout) = tokio::io::duplex(1);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));
    stdin.write_all(&b"{\n".repeat(24)).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("queue saturation must end the bridge before the write deadline")
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("stdout response queue is full"));
}

#[tokio::test]
async fn stdio_caps_in_flight_requests_and_closes_them_at_eof() {
    let temp = TempDirGuard::new("stdio-cap");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let manager = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (_, backend) = manager.initialize_or_rotate(true).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_endpoint_atomic(
        &paths,
        &EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id: Uuid::new_v4(),
            data_dir_id: paths.data_dir_id.clone(),
            pid: std::process::id(),
            http_addr: listener.local_addr().unwrap(),
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: 1,
            credential_backend: backend,
            credential_generation: 1,
            credential_revoked: false,
        },
    )
    .unwrap();
    let cfg = StdioBridgeConfig::admin_probe(paths, CredentialPolicy::ProtectedFileOnly);
    let (mut stdin, reader) = tokio::io::duplex(8192);
    let (writer, stdout) = tokio::io::duplex(8192);
    let task = tokio::spawn(run_stdio_bridge_io(reader, writer, cfg));
    for id in 0..24 {
        stdin
            .write_all(
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n").as_bytes(),
            )
            .await
            .unwrap();
    }
    let mut lines = BufReader::new(stdout).lines();
    let mut sockets = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        for _ in 0..8 {
            let line = lines.next_line().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["error"]["code"],
                -32004
            );
        }
        for _ in 0..16 {
            sockets.push(listener.accept().await.unwrap().0);
        }
    })
    .await
    .expect("16 requests admitted, 8 rate limited");
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for mut socket in sockets {
        let mut drained = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(1), socket.read_to_end(&mut drained))
            .await
            .expect("accepted sockets must close promptly");
        assert!(
            result.is_ok()
                || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset)
        );
    }
}

#[path = "support/workspace_config.rs"]
mod workspace_config;

#[path = "support/bridge_lifecycle.rs"]
mod bridge_lifecycle;

#[path = "support/overview.rs"]
mod overview;

#[path = "support/daily.rs"]
mod daily;

#[path = "support/daily_park.rs"]
mod daily_park;

#[path = "support/daily_e3c.rs"]
mod daily_e3c;

#[path = "support/daily_e3d.rs"]
mod daily_e3d;

#[path = "support/daily_e3d_extra.rs"]
mod daily_e3d_extra;
