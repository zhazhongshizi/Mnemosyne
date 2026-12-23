use super::*;
use std::io::Write as _;

#[cfg(windows)]
#[path = "../../../../crates/platform/tests/support/daily_base.rs"]
pub(super) mod daily_base;

const REMEMBER: &[&str] = &["--json", "daily", "remember", "--stdin", "--confirm"];
const STATUS: &[&str] = &["--json", "daily", "status"];

fn isolate(cmd: &mut Command, home: &Path) {
    let u = home.join("Library").join("Application Support");
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", &u)
        .env("XDG_DATA_HOME", &u)
        .env("APPDATA", home)
        .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR);
}
fn invoke(home: &Path, args: &[&str], bytes: &[u8], code: i32) -> Value {
    let mut cmd = Command::new(bin_path());
    isolate(&mut cmd, home);
    let mut child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(bytes);
    let out = child.wait_with_output().unwrap();
    assert!(out.stderr.is_empty());
    assert!(out.stdout.len() <= 4096);
    assert_eq!(out.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let actual = out.status.code().unwrap();
    if code < 0 {
        assert!([0, 1, 3].contains(&actual));
    } else {
        assert_eq!(actual, code, "{v}");
    }
    let code = actual;
    assert_eq!(
        v["result"],
        ["observed", "unavailable", "invalid", "attention"][code as usize]
    );
    assert_eq!(
        v["unobserved"],
        json!({"credential_possession":"unknown","app_loaded":"unknown","approval":"unknown","bridge":"unknown"})
    );
    let obj = v.as_object().unwrap();
    if v["action"] == "status" && obj.contains_key("reader") {
        assert_eq!(obj.len(), 8);
        let reader = v["reader"].as_object().unwrap();
        assert!(reader.contains_key("remaining_ms"));
        assert!(reader["reissue_eligible"].is_boolean());
        assert!(reader["next"].is_string());
    } else {
        assert_eq!(obj.len(), 7);
    }
    if code != 0 {
        assert!(v["client"].is_null());
    }
    assert!(!v.to_string().contains("SENTINEL"));
    v
}

#[test]
fn daily_routes_before_stdin_fallback_and_never_creates_base() {
    let tmp = TempDirGuard::new("daily-args");
    for args in [
        REMEMBER,
        &["--json", "daily", "status", "--stdin"],
        &["--json", "daily", "SENTINEL"],
        &["--data-dir", "SENTINEL", "--json", "daily", "status"],
        &[
            "--json",
            "daily",
            "remember",
            "--stdin",
            "--stdin",
            "--confirm",
        ],
    ] {
        assert_eq!(
            invoke(&tmp.0, args, b"{}", 2)["reasons"],
            json!(["invalid_input"])
        );
    }
    invoke(&tmp.0, REMEMBER, &vec![b' '; 32769], 2);
    assert_eq!(
        invoke(&tmp.0, STATUS, b"", 1)["reasons"],
        json!(["profile_invalid"])
    );
    let mut cmd = Command::new(bin_path());
    isolate(&mut cmd, &tmp.0);
    let mut child = cmd
        .args(REMEMBER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _held = child.stdin.take().unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["reasons"],
        json!(["timeout"])
    );
    let mut human = Command::new(bin_path());
    isolate(&mut human, &tmp.0);
    let out = human
        .args(["daily", "SENTINEL", "--stdin"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stderr.is_empty() && !String::from_utf8_lossy(&out.stdout).contains("SENTINEL"));
    assert!(!tmp.0.join("Library").exists());
}

fn snapshot(root: &Path) -> Vec<(PathBuf, String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let p = entry.unwrap().path();
        if p.to_string_lossy().ends_with("-shm") {
            continue;
        }
        let dir = p.is_dir();
        let key = mnemosyne_platform::workspace::managed_key(&p, dir).unwrap();
        let bytes = if dir {
            out.extend(snapshot(&p));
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
#[test]
fn daily_codex() {
    roundtrip("codex")
}
#[test]
fn daily_antigravity() {
    roundtrip("antigravity")
}

fn roundtrip(client: &str) {
    // Windows TEMP can grant other sandbox accounts DELETE_CHILD. Allocate
    // one private test root under the user profile, outside all app bases.
    #[cfg(windows)]
    let temp = {
        let path = PathBuf::from(env::var_os("USERPROFILE").unwrap())
            .join(format!("mnem-SENTINEL-{}", Uuid::new_v4()));
        ensure_private_dir(&path).unwrap();
        TempDirGuard(path)
    };
    #[cfg(unix)]
    let temp = TempDirGuard::new("daily-SENTINEL");
    let base = fs::canonicalize(&temp.0).unwrap();
    let home = base.join("用户 home");
    let u = home.join("Library").join("Application Support");
    #[cfg(windows)]
    {
        ensure_private_dir(u.parent().unwrap()).unwrap();
        daily_base::create_user_base(&u);
    }
    #[cfg(unix)]
    ensure_private_dir(&u).unwrap();
    let f = u.join("mnemosyne-daily");
    let profile = f.join("target-v1.json");
    let status = |code| invoke(&home, STATUS, b"", code);
    assert_eq!(status(1)["reasons"], json!(["profile_missing"]));
    assert!(!f.exists());
    let d = base.join("数据 D");
    let r = base.join("运行 R");
    // Keep the workspace independent from U. A test runner can put its
    // temporary directory on another volume without changing production paths.
    let workspace_temp = TempDirGuard::new("daily-root");
    let w = fs::canonicalize(&workspace_temp.0)
        .unwrap()
        .join("工作区 根");
    fs::create_dir(&w).unwrap();
    let mut git = Command::new("git");
    isolate(&mut git, &home);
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
    let cmd = |args: &[&str]| {
        let mut c = cli_command(&d, Some(&r), None, args);
        isolate(&mut c, &home);
        c
    };
    let mut daemon = StdChildGuard(Some(
        cmd(&["daemon"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let instance = await_ready(&mut daemon, &d, Some(&r)).to_string();
    let run = |args: &[&str]| -> Value {
        let out = cmd(args).output().unwrap();
        assert!(out.status.success(), "{}", args[0]);
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let id = |args: &[&str], field: &str| run(args)[field].as_str().unwrap().to_owned();
    let p = id(&["identity", "create-project", "SENTINEL"], "project_id");
    let ws = id(
        &["identity", "register-workspace", &p, w.to_str().unwrap()],
        "workspace_id",
    );
    let s = id(&["identity", "create-agent"], "principal_id");
    let q = json!({"version":1,"data_dir":d,"runtime_dir":r,"backend":"file","expected_instance":instance,
                 "project_id":p,"workspace_id":ws,"workspace_root":w,"principal_id":s});
    let bytes = serde_json::to_vec(&q).unwrap();
    let remember = |code| invoke(&home, REMEMBER, &bytes, code);
    assert_eq!(remember(3)["reasons"], json!(["clock_unknown"]));
    let issue = || {
        id(
            &["identity", "issue-credential", &s, "--ttl-seconds", "600"],
            "credential_id",
        )
    };
    let mut mismatch = q.clone();
    mismatch["expected_instance"] = json!(Uuid::new_v4());
    assert_eq!(
        invoke(&home, REMEMBER, &serde_json::to_vec(&mismatch).unwrap(), 3)["binding"],
        "conflict"
    );
    mismatch["expected_instance"] = json!(instance);
    mismatch["backend"] = json!("os_keyring");
    assert_eq!(
        invoke(&home, REMEMBER, &serde_json::to_vec(&mismatch).unwrap(), 3)["binding"],
        "conflict"
    );
    let cred = issue();
    let report = remember(3);
    assert_eq!(
        report["reasons"],
        json!(["scope_mismatch", "delivery_mismatch"])
    );
    assert!(!f.exists());
    run(&["identity", "grant", &s, &p, "read"]);
    run(&[
        "workspace-config",
        "apply",
        "--root",
        w.to_str().unwrap(),
        "--project-id",
        &p,
        "--workspace-id",
        &ws,
        "--client",
        client,
        "--role",
        "read",
        "--agent-credential",
        &cred,
        "--confirm",
    ]);
    let state = || (snapshot(&d), snapshot(&r), snapshot(&w));
    let before = state();
    let created = if client == "codex" {
        let gate = std::sync::Barrier::new(2);
        let race = || {
            gate.wait();
            invoke(&home, REMEMBER, &bytes, -1)
        };
        let results = thread::scope(|scope| {
            let a = scope.spawn(race);
            let b = race();
            [a.join().unwrap(), b]
        });
        assert_eq!(
            results.iter().filter(|v| v["binding"] == "created").count(),
            1,
            "{results:?}"
        );
        for item in &results {
            assert_eq!(item["action"], "remember");
            match (item["result"].as_str(), item["binding"].as_str()) {
                (Some("observed"), Some("created" | "existing")) => {
                    assert_eq!(item["client"], client);
                    assert_eq!(item["reasons"], json!([]));
                }
                (Some("attention"), Some("conflict")) => {
                    assert_eq!(item["reasons"], json!(["binding_changed"]))
                }
                // E.2 can reject a simultaneous management read with HTTP 409
                // before either caller reaches the no-replace file operation.
                (Some("unavailable"), Some("unknown")) => assert!(
                    item["reasons"] == json!(["conflict"])
                        || item["reasons"] == json!(["profile_invalid"]),
                    "{item}"
                ),
                _ => panic!("unexpected concurrent remember result: {item}"),
            }
        }
        results
            .into_iter()
            .find(|v| v["binding"] == "created")
            .unwrap()
    } else {
        remember(0)
    };
    assert_eq!(created["binding"], "created");
    assert_eq!(created["client"], client);
    let saved = snapshot(&f);
    assert_eq!(saved.len(), 1);
    for v in [remember(0), status(0), status(0)] {
        assert_eq!(v["binding"], "existing");
        assert_eq!(v["client"], client);
        for secret in [&s, &cred, &instance, &ws, &p] {
            assert!(!v.to_string().contains(secret));
        }
    }
    assert!(
        before == state(),
        "persistent database/WAL, D, R or workspace changed"
    );
    assert_eq!(snapshot(&f), saved);
    let mut other = q.clone();
    other["expected_instance"] = json!(Uuid::new_v4());
    assert_eq!(
        invoke(&home, REMEMBER, &serde_json::to_vec(&other).unwrap(), 3)["binding"],
        "conflict"
    );
    assert_eq!(snapshot(&f), saved);
    let original = fs::read_to_string(&profile).unwrap();
    assert!(!original.contains(&cred));
    let link = f.join("second");
    fs::hard_link(&profile, &link).unwrap();
    assert_eq!(status(1)["reasons"], json!(["profile_invalid"]));
    fs::remove_file(link).unwrap();
    for bad in [
        String::from_utf8_lossy(&original.as_bytes()[..original.len() / 2]).into_owned(),
        original.replace("\"pins\":{", "\"pins\":{\"extra\":0,"),
        original.replace(
            "\"target\":{",
            &format!("\"target\":{{{}", " ".repeat(32768)),
        ),
        original.replace("\"version\":1,", "\"version\":1,\"version\":1,"),
        original.replace("\"version\":1,\"data_dir", "\"version\":2,\"data_dir"),
        original.replace("\"pins\":{", "\"pins\":{\"data\":\"abc\","),
        original.replace("\"target\":{", "\"target\":{\"version\":1,"),
        original.replace("\"target\":{", "\"target\":{\"token\":1,"),
        original.replace(&s, &Uuid::nil().to_string()),
        original.replace("\"version\":1", "\"version\":9"),
        format!("{original}{{}}"),
    ] {
        fs::write(&profile, &bad).unwrap();
        assert_eq!(status(1)["reasons"], json!(["profile_invalid"]));
        assert_eq!(fs::read_to_string(&profile).unwrap(), bad);
    }
    let mut wrong: Value = serde_json::from_str(&original).unwrap();
    for field in ["pins", "target"] {
        let mut bad = wrong.clone();
        bad[field] = json!([]);
        fs::write(&profile, bad.to_string()).unwrap();
        assert_eq!(status(1)["reasons"], json!(["profile_invalid"]));
    }
    wrong["pins"]["data"] = wrong["pins"]["workspace"].clone();
    fs::write(&profile, wrong.to_string()).unwrap();
    assert_eq!(status(3)["binding"], "conflict");
    wrong["pins"]["data"] = json!("01:02");
    fs::write(&profile, wrong.to_string()).unwrap();
    assert_eq!(status(1)["reasons"], json!(["profile_invalid"]));
    fs::write(&profile, &original).unwrap();
    run(&["identity", "revoke-credential", &cred]);
    assert_eq!(status(3)["reasons"], json!(["reader_revoked"]));
    // E.3c exact-selector admission: issuing a second uninstalled credential MUST NOT
    // satisfy `daily status` for the revoked installed selector.
    issue();
    let after_uninstalled = status(3);
    assert_eq!(
        after_uninstalled["unobserved"]["credential_possession"],
        "unknown"
    );
    assert!(
        after_uninstalled["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("reader_revoked"))
    );
    assert!(
        after_uninstalled["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("other_active_credential"))
    );
    issue();
    assert!(
        status(3)["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("other_active_credential"))
    );
    run(&["identity", "grant", &s, &p, "write"]);
    assert!(
        status(3)["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("scope_mismatch"))
    );
    run(&["identity", "remove-grant", &s, &p]);
    assert_eq!(status(3)["binding"], "existing");
    assert_eq!(snapshot(&f), saved);
    run(&["stop", "--expect-instance", &instance]);
    daemon.0.take().unwrap().wait().unwrap();
    status(1);
}
