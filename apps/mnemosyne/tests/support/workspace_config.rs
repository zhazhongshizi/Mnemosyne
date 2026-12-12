use super::write_guard::identity;
use super::*;

#[test]
fn workspace_config_safe_delivery_conflicts_and_scope() {
    let tmp = TempDirGuard::new("adapter");
    // Canonicalize the macOS system temp alias before registering any paths.
    let base = tmp.0.canonicalize().unwrap();
    let dir = base.join("数据 local");
    let root = base.join("项目 git");
    let exports = dir.join("workspace-config-exports");
    let export = exports.join("mnem-r");
    fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(r.status.success(), "{args:?}");
        r.stdout
    };
    git(&["init", "-q"]);
    let mut daemon = foreground_daemon(&dir, None);
    await_ready(&mut daemon, &dir, None);
    let id = |args: &[&str]| identity(&dir, args, None);
    let p = id(&["create-project", "one"]);
    let project = p["project_id"].as_str().unwrap();
    let info = id(&["register-workspace", project, root.to_str().unwrap()]);
    let ws = info["workspace_id"].as_str().unwrap();
    let new_reader = || {
        let a = id(&["create-agent"]);
        let s = a["principal_id"].as_str().unwrap();
        id(&["grant", s, project, "read"]);
        let c = id(&["issue-credential", s, "--ttl-seconds", "600"]);
        (
            s.to_string(),
            c["credential_id"].as_str().unwrap().to_string(),
        )
    };
    let (reader, cred) = new_reader();
    let run =
        |action: &str, client: &str, role: &str, credential: &str, extra: &[&str], ok: bool| {
            let mut args = vec![
                "workspace-config",
                action,
                "--root",
                root.to_str().unwrap(),
                "--project-id",
                project,
                "--workspace-id",
                ws,
                "--client",
                client,
                "--role",
                role,
                "--agent-credential",
                credential,
            ];
            if action != "preview" {
                args.push("--confirm");
            }
            args.extend(extra);
            let r = cli_command(&dir, None, None, &args).output().unwrap();
            let out = String::from_utf8(r.stdout).unwrap();
            let err = String::from_utf8(r.stderr).unwrap();
            assert_eq!(
                r.status.success(),
                ok,
                "{action} {client} {role}: {out} {err}"
            );
            for sensitive in [credential, "数据 local", "项目 git"] {
                assert!(!out.contains(sensitive) && !err.contains(sensitive));
            }
            serde_json::from_str::<Value>(&out).unwrap_or(Value::Null)
        };
    let codex = |action: &str, ok: bool| run(action, "codex", "read", &cred, &[], ok);
    run(
        "preview",
        "codex",
        "read",
        "invalid-synthetic-sentinel",
        &[],
        false,
    );
    let target = root.join(".codex/config.toml");
    assert_eq!(codex("preview", true)["destination_preflight"], false);
    codex("apply", false);
    assert!(!target.exists());
    fs::write(root.join(".git/info/exclude"), "/.codex/config.toml\n").unwrap();
    assert_eq!(codex("preview", true)["destination_preflight"], true);
    assert!(!target.exists());
    let global = cli_command(
        &dir,
        None,
        None,
        &[
            "workspace-config",
            "apply",
            "--root",
            root.to_str().unwrap(),
            "--project-id",
            project,
            "--workspace-id",
            ws,
            "--client",
            "codex",
            "--agent-credential",
            &cred,
            "--confirm",
        ],
    )
    .env("CODEX_HOME", root.join(".codex"))
    .output()
    .unwrap();
    assert!(!global.status.success() && !target.exists());
    fs::create_dir(root.join(".codex")).unwrap();
    fs::write(&target, "user-owned").unwrap();
    codex("apply", false);
    assert_eq!(fs::read_to_string(&target).unwrap(), "user-owned");
    git(&["add", "-f", "--", ".codex/config.toml"]);
    fs::remove_file(&target).unwrap();
    codex("apply", false);
    git(&["rm", "--cached", "-f", "--", ".codex/config.toml"]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join("missing"), &target).unwrap();
        codex("apply", false);
        assert!(target.is_symlink());
        fs::remove_file(&target).unwrap();
    }
    // Even a valid inner exclusion cannot protect an outer repository index.
    fs::create_dir(base.join(".git")).unwrap();
    codex("apply", false);
    fs::remove_dir(base.join(".git")).unwrap();
    let other = id(&["create-project", "other"]);
    let other = other["project_id"].as_str().unwrap();
    id(&["grant", &reader, other, "read"]);
    codex("apply", false);
    id(&["remove-grant", &reader, other]);
    run("apply", "codex", "write", &cred, &[], false);
    assert_eq!(codex("apply", true)["action"], "installed");
    let original = fs::read_to_string(&target).unwrap();
    assert!(
        !original.contains("timeout-secs")
            && !original.contains("exit-on-auth-failure")
            && !original.contains("max-runtime")
    );
    let limits = [
        "--idle-timeout-secs",
        "60",
        "--max-runtime-secs",
        "600",
        "--exit-on-auth-failure",
    ];
    run("apply", "codex", "read", &cred, &limits, false);
    let preview = run("preview", "codex", "read", &cred, &limits, true);
    let redacted = preview["redacted_files"][0]
        .as_str()
        .unwrap()
        .lines()
        .nth(2)
        .unwrap()
        .strip_prefix("args = ")
        .unwrap();
    let args: Vec<String> = serde_json::from_str(redacted).unwrap();
    assert_eq!(args[9..], limits);
    assert_eq!(args[8], "<selector>");
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
    assert!(original.contains(&cred) && original.contains("project_list"));
    assert!(!original.contains("memory_write") && !original.contains("admin-probe"));
    assert_eq!(codex("apply", true)["action"], "unchanged");
    assert!(git(&["status", "--porcelain", "--untracked-files=all"]).is_empty());
    let saved = base.join("original");
    fs::rename(&target, &saved).unwrap();
    write_private_file_atomic(&base.join("replacement"), original.as_bytes()).unwrap();
    fs::rename(base.join("replacement"), &target).unwrap();
    codex("remove", false);
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
    fs::remove_file(&target).unwrap();
    fs::rename(&saved, &target).unwrap();
    fs::write(&target, "edited").unwrap();
    codex("apply", false);
    codex("remove", false);
    assert_eq!(fs::read_to_string(&target).unwrap(), "edited");
    fs::write(&target, &original).unwrap();
    id(&["revoke-credential", &cred]);
    codex("apply", false);
    assert_eq!(codex("remove", true)["action"], "removed");
    assert_eq!(codex("remove", true)["action"], "absent");

    ensure_private_dir(&exports).unwrap();
    ensure_private_dir(&export).unwrap();
    let (_, second) = new_reader();
    let agy = |act: &str, folder: &Path, ok: bool| {
        run(
            act,
            "antigravity",
            "read",
            &second,
            &["--export-dir", folder.to_str().unwrap()],
            ok,
        )
    };
    run("apply", "antigravity", "read", &second, &[], false);
    let unsafe_dir = root.join("mnem-r");
    ensure_private_dir(&unsafe_dir).unwrap();
    agy("export", &unsafe_dir, false);
    let outside = base.join("mnem-r");
    ensure_private_dir(&outside).unwrap();
    agy("export", &outside, false);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(agy("export", &export, true)["action"], "exported");
    assert_eq!(agy("export", &export, true)["action"], "unchanged");
    assert!(!root.join(".agents").exists());
    let manifest = export.join("plugin.json");
    let config = export.join("mcp_config.json");
    let mcp: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["mem-r"]["args"][8], second);
    let original_manifest = fs::read(&manifest).unwrap();
    fs::write(&manifest, "modified").unwrap();
    agy("remove", &export, false);
    assert!(config.exists());
    fs::write(&manifest, original_manifest).unwrap();
    assert_eq!(agy("remove", &export, true)["action"], "removed");
    assert!(!config.exists() && !manifest.exists());
    let mut extra = vec!["--export-dir", export.to_str().unwrap()];
    extra.extend(limits);
    run("export", "antigravity", "read", &second, &extra, true);
    let mcp: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    let args = mcp["mcpServers"]["mem-r"]["args"].as_array().unwrap();
    assert_eq!(json!(&args[9..]), json!(limits));
    agy("remove", &export, true);
    assert_eq!(run_cli_json(&dir, &["stop"]).0, 0);
}

#[test]
fn workspace_config_writer_requires_exact_active_permit() {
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
    fs::write(root.join(".git/info/exclude"), "/.codex/config.toml\n").unwrap();
    let mut daemon = foreground_daemon(&data, None);
    await_ready(&mut daemon, &data, None);
    let id = |args: &[&str]| identity(&data, args, None);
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
    let other = issue();
    let apply = |cred: &str, role: &str, ws: &str| {
        run_cli_json(
            &data,
            &[
                "workspace-config",
                "apply",
                "--root",
                root.to_str().unwrap(),
                "--client",
                "codex",
                "--role",
                role,
                "--workspace-id",
                ws,
                "--project-id",
                project,
                "--agent-credential",
                cred,
                "--confirm",
            ],
        )
        .0
    };
    assert_ne!(apply(&c, "write", ws), 0);
    assert_ne!(apply(&c, "read", ws), 0);
    let permit = json!({"project_id":project,"principal_id":principal,"credential_id":c,
        "issue_request_id":Uuid::new_v4(),"expected_auth_version":s["grant"]["auth_version"],
        "expected_write_generation":s["write_generation"],"ttl_ms":720000,
        "run_deadline_ms":s["last_accepted_ms"].as_i64().unwrap()+720000,
        "max_writes":2,"max_bytes_per_write":8192,"max_total_bytes":12288,
        "operations":[{"operation":"memory_write","max_writes":1},{"operation":"session_checkpoint","max_writes":1}]});
    identity(
        &data,
        &["issue-project-write-permit"],
        Some(permit.to_string().as_bytes()),
    );
    assert_ne!(apply(&other, "write", ws), 0);
    assert_ne!(apply(&c, "write", &Uuid::new_v4().to_string()), 0);
    assert_eq!(apply(&c, "write", ws), 0);
    assert_eq!(status()["permit"]["used_writes"], 0);
    id(&["remove-grant", principal, project]);
    assert_ne!(apply(&c, "write", ws), 0);
    assert_eq!(run_cli_json(&data, &["stop"]).0, 0);
}
