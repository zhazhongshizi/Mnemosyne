use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, LockDiagnosticMetadata, PlatformError,
    SecretToken, ensure_private_dir, loosen_permissions_for_testing, read_endpoint_checked,
    resolve_and_prepare_paths, write_endpoint_atomic,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
    ENDPOINT_SCHEMA_VERSION, EndpointMetadata,
};
use uuid::Uuid;

const LOCK_HOLDER_ENV: &str = "MNEMOSYNE_TEST_LOCK_HOLDER_PATH";

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let p = env::temp_dir().join(format!("mnemosyne-pal-{label}-{}", Uuid::new_v4()));
        ensure_private_dir(&p).expect("create private temp dir");
        Self(p)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for i in 0..5_u64 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(10 * (i + 1)));
        }
    }
}

struct ChildKillGuard(Option<Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn lock_holder_subprocess_entrypoint() {
    let Some(lock_os) = env::var_os(LOCK_HOLDER_ENV) else {
        return;
    };
    let lock_path = PathBuf::from(lock_os);
    let _lock = DataDirLock::try_acquire(&lock_path, Uuid::new_v4())
        .expect("child process must acquire exclusive OS lock");
    println!("LOCK_HELD_READY");
    std::io::stdout().flush().expect("flush");
    thread::sleep(Duration::from_secs(20));
}

#[test]
fn multi_process_singleton_lock_contention_and_forcible_kill_recovery() {
    let temp = TempDirGuard::new("lock-contention");
    let lock_path = temp.0.join("daemon.lock");

    // 1. Pre-populate a fake PID diagnostic file WITHOUT an OS lock -> must NOT block acquisition!
    let fake_diag = LockDiagnosticMetadata {
        pid: std::process::id(),
        instance_id: Uuid::new_v4(),
        locked_at_unix_ms: 12345,
    };
    mnemosyne_platform::write_private_file_atomic(
        &lock_path,
        &serde_json::to_vec(&fake_diag).expect("serialize fake pid"),
    )
    .expect("write fake pid file");

    {
        let transient = DataDirLock::try_acquire(&lock_path, Uuid::new_v4())
            .expect("stale unlocked diagnostic file must never block OS lock");
        drop(transient);
    }

    // 2. Spawn real OS child process holding the exclusive lock
    let exe = env::current_exe().expect("current test exe");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "lock_holder_subprocess_entrypoint",
            "--nocapture",
        ])
        .env(LOCK_HOLDER_ENV, &lock_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn lock holder");

    let stdout = child.stdout.take().expect("child stdout");
    let mut guard = ChildKillGuard(Some(child));
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut ready = false;
    while reader.read_line(&mut line).expect("read stdout") > 0 {
        if line.contains("LOCK_HELD_READY") {
            ready = true;
            break;
        }
        line.clear();
    }
    assert!(ready, "lock holder child did not report ready");

    // 3. Concurrent contenders across 4 threads must all fail immediately with AlreadyLocked
    let mut handles = Vec::new();
    for _ in 0..4 {
        let p = lock_path.clone();
        handles.push(thread::spawn(move || {
            DataDirLock::try_acquire(&p, Uuid::new_v4())
        }));
    }
    for h in handles {
        let err = h
            .join()
            .expect("join contender")
            .expect_err("must be locked");
        assert!(matches!(err, PlatformError::AlreadyLocked(_)));
    }

    // 4. Forcibly kill the lock holder (TerminateProcess on Windows, SIGKILL on Unix/macOS)
    let mut killed = guard.0.take().expect("take child");
    killed.kill().expect("kill child");
    let status = killed.wait().expect("wait child");
    assert!(!status.success());

    // 5. OS kernel must have released the lock automatically -> immediate re-acquisition succeeds!
    let recovered_lock = DataDirLock::try_acquire(&lock_path, Uuid::new_v4())
        .expect("OS lock must release immediately after forcible process kill");
    drop(recovered_lock);
}

#[test]
fn credential_file_and_runtime_dir_permission_and_acl_negative_tests() {
    let temp = TempDirGuard::new("acl-perms");
    let data_dir = temp.0.join("data");
    let paths = resolve_and_prepare_paths(Some(&data_dir), None).expect("resolve paths");

    // Store credential using ProtectedFileOnly (models headless Linux fallback & Windows DACL file)
    let creds = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (token, backend) = creds
        .initialize_or_rotate(true)
        .expect("write protected secret file");
    assert_eq!(backend, CredentialBackendKind::ProtectedSecretFile);

    // Publish endpoint.json and assert it contains ZERO secret token characters
    let ep = EndpointMetadata {
        schema_version: ENDPOINT_SCHEMA_VERSION,
        control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
        instance_id: Uuid::new_v4(),
        data_dir_id: paths.data_dir_id.clone(),
        pid: 1,
        http_addr: "127.0.0.1:43210".parse().expect("socket addr"),
        mcp_path: DEFAULT_MCP_PATH.to_owned(),
        control_path: DEFAULT_CONTROL_PATH.to_owned(),
        started_at_unix_ms: 100,
        credential_backend: backend,
        credential_generation: 1,
        credential_revoked: false,
    };
    write_endpoint_atomic(&paths, &ep).expect("write endpoint");
    let ep_raw = fs::read_to_string(&paths.endpoint_file).expect("read raw endpoint");
    assert!(
        !ep_raw.contains(token.as_hex_str()),
        "endpoint.json must never contain plaintext token"
    );

    // Valid private permissions succeed
    let (loaded, _) = creds
        .load(Some(CredentialBackendKind::ProtectedSecretFile))
        .expect("load valid private credential");
    assert_eq!(loaded, token);

    // NEGATIVE TEST 1: Loosen permissions/ACL on `auth.token` (`0644` on Unix / `Everyone` read ACE on Windows)
    loosen_permissions_for_testing(&paths.secret_file, false).expect("loosen secret file");
    let bad_file_err = creds
        .load(Some(CredentialBackendKind::ProtectedSecretFile))
        .expect_err("overly broad credential file permissions/ACL must be rejected");
    assert!(
        matches!(bad_file_err, PlatformError::PermissionTooBroad { .. }),
        "expected PermissionTooBroad, got {bad_file_err:?}"
    );

    // Revoke cleans up the file
    creds.revoke(backend).expect("revoke secret file");
    assert!(!paths.secret_file.exists());

    // NEGATIVE TEST 2: Loosen permissions/ACL on `runtime_dir` (`0755` on Unix / `Everyone` ACE on Windows)
    loosen_permissions_for_testing(&paths.runtime_dir, true).expect("loosen runtime dir");
    let bad_dir_read = read_endpoint_checked(&paths)
        .expect_err("endpoint inside insecure runtime_dir must be rejected");
    assert!(matches!(
        bad_dir_read,
        PlatformError::PermissionTooBroad { .. }
    ));

    let bad_dir_ensure = ensure_private_dir(&paths.runtime_dir)
        .expect_err("ensure_private_dir must refuse pre-existing insecure directory");
    assert!(matches!(
        bad_dir_ensure,
        PlatformError::PermissionTooBroad { .. }
    ));
}

#[test]
fn credential_rotation_revocation_and_optional_os_keyring_roundtrip() {
    let temp = TempDirGuard::new("cred-lifecycle");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("d")), None).expect("paths");

    // 1. SecretToken redacts Debug and matches constant-time header
    let tok = SecretToken::generate().expect("generate");
    assert_eq!(format!("{tok:?}"), "SecretToken([REDACTED])");
    let hdr = tok.to_bearer_header_value();
    assert!(tok.matches_authorization_header(hdr.as_bytes()));
    assert!(!tok.matches_authorization_header(b"Bearer wrong"));

    // 2. ProtectedFileOnly rotate & revoke
    let file_mgr = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (t1, _) = file_mgr.initialize_or_rotate(true).expect("init t1");
    let (t2, _) = file_mgr.initialize_or_rotate(true).expect("rotate t2");
    assert_ne!(t1, t2);
    let (loaded_t2, _) = file_mgr
        .load(Some(CredentialBackendKind::ProtectedSecretFile))
        .expect("load t2");
    assert_eq!(loaded_t2, t2);
    file_mgr
        .revoke(CredentialBackendKind::ProtectedSecretFile)
        .expect("revoke");
    assert!(matches!(
        file_mgr.load(Some(CredentialBackendKind::ProtectedSecretFile)),
        Err(PlatformError::CredentialNotFound(_))
    ));

    // 3. AutoSafe policy succeeds on every platform (either OS keyring or verified 0600/DACL file)
    // Always revoke at end so no test entry remains in host keyring!
    let auto_mgr = CredentialManager::new(&paths, CredentialPolicy::AutoSafe);
    struct RevokeGuard(CredentialManager, CredentialBackendKind);
    impl Drop for RevokeGuard {
        fn drop(&mut self) {
            let _ = self.0.revoke(self.1);
        }
    }
    let (auto_tok, chosen_backend) = auto_mgr
        .initialize_or_rotate(true)
        .expect("AutoSafe credential init must succeed");
    let cleanup = RevokeGuard(auto_mgr.clone(), chosen_backend);
    let (auto_loaded, _) = auto_mgr
        .load(Some(chosen_backend))
        .expect("AutoSafe credential load must succeed");
    assert_eq!(auto_tok, auto_loaded);
    drop(cleanup);
}

#[cfg(unix)]
#[test]
fn protected_paths_reject_untrusted_ancestors_and_linked_file_objects() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = TempDirGuard::new("linked-paths");
    let path = temp.0.join("token");
    mnemosyne_platform::write_private_file_atomic(&path, b"synthetic secret").unwrap();
    let link = temp.0.join("daemon.lock");
    symlink(&path, &link).unwrap();
    assert!(matches!(
        DataDirLock::try_acquire(&link, Uuid::new_v4()),
        Err(PlatformError::SymlinkRejected(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"synthetic secret");
    fs::remove_file(&link).unwrap();
    fs::hard_link(&path, &link).unwrap();
    assert!(matches!(
        mnemosyne_platform::read_private_file_checked(&path, 64),
        Err(PlatformError::PermissionTooBroad { .. })
    ));
    fs::remove_file(&link).unwrap();
    assert_eq!(
        mnemosyne_platform::read_private_file_checked(&path, 64).unwrap(),
        b"synthetic secret"
    );
    let inner = temp.0.join("inner");
    ensure_private_dir(&inner).unwrap();
    fs::set_permissions(&temp.0, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        ensure_private_dir(&inner),
        Err(PlatformError::PermissionTooBroad { .. })
    ));
}

#[test]
fn private_file_publication_and_replacement_in_an_ordinary_long_directory() {
    let temp = TempDirGuard::new("private-file-long-directory");
    let mut parent = temp.0.clone();
    for index in 0..3 {
        parent.push(format!("long-{index}-{}", "ordinary".repeat(8)));
        ensure_private_dir(&parent).unwrap();
    }
    let path = parent.join("fixture.json");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        assert!(path.as_os_str().encode_wide().count() > 260);
    }

    for payload in [b"synthetic first".as_slice(), b"synthetic replacement"] {
        mnemosyne_platform::write_private_file_atomic(&path, payload).unwrap();
        mnemosyne_platform::verify_private_file(&path).unwrap();
        assert_eq!(
            mnemosyne_platform::read_private_file_checked(&path, 64).unwrap(),
            payload,
        );
    }
    let mut published = fs::read_dir(parent).unwrap();
    assert_eq!(
        published.next().unwrap().unwrap().file_name(),
        "fixture.json"
    );
    assert!(
        published.next().is_none(),
        "unexpected leftover temporary file"
    );
}

#[cfg(windows)]
#[test]
fn opened_credential_rejects_inherited_dacl_even_inside_a_private_directory() {
    let temp = TempDirGuard::new("inherited-dacl");
    let path = temp.0.join("token");
    fs::write(&path, b"synthetic secret").unwrap();
    assert!(matches!(
        mnemosyne_platform::read_private_file_checked(&path, 64),
        Err(PlatformError::PermissionTooBroad { .. })
    ));
    mnemosyne_platform::write_private_file_atomic(&path, b"protected fixture").unwrap();
    assert_eq!(
        mnemosyne_platform::read_private_file_checked(&path, 64).unwrap(),
        b"protected fixture"
    );
}

#[test]
#[ignore = "requires an explicitly authorized native interactive OS credential store"]
fn required_native_keyring_uses_isolated_agent_slots_without_fallback() {
    use mnemosyne_platform::{ENV_AUTH_TOKEN_VAR, credentials::agent_credential_id};
    use mnemosyne_protocol::identity::CredentialId;

    assert!(
        env::var_os(ENV_AUTH_TOKEN_VAR).is_none(),
        "unset the external admin token in this test process only; do not print it"
    );
    let temp = TempDirGuard::new("synthetic-os-keyring");
    let mut paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    // Explicit random synthetic admin namespace. Agent targets use the
    // normal application service, but their per-instance digest and selectors
    // are freshly generated solely for this test.
    paths.keyring_service = format!("mnemosyne-test-synthetic-{}", Uuid::new_v4());
    paths.keyring_account = Uuid::new_v4().to_string();
    let admin = CredentialManager::new(&paths, CredentialPolicy::OsKeyringOnly);
    let first = SecretToken::generate_agent().unwrap();
    let fresh = SecretToken::generate_agent().unwrap();
    let first_id = agent_credential_id(&first.agent_verifier());
    let fresh_id = agent_credential_id(&fresh.agent_verifier());
    assert_ne!(first_id, fresh_id);
    let first_slot =
        CredentialManager::for_agent(&paths, CredentialPolicy::OsKeyringOnly, first_id);
    let fresh_slot =
        CredentialManager::for_agent(&paths, CredentialPolicy::OsKeyringOnly, fresh_id);
    struct Revoke(Vec<CredentialManager>);
    impl Drop for Revoke {
        fn drop(&mut self) {
            for manager in &self.0 {
                let _ = manager.revoke(CredentialBackendKind::OsKeyring);
            }
        }
    }
    let cleanup = Revoke(vec![admin.clone(), first_slot.clone(), fresh_slot.clone()]);
    let (admin_token, backend) = admin.initialize_or_rotate(true).unwrap();
    assert_eq!(backend, CredentialBackendKind::OsKeyring);
    assert_eq!(
        first_slot.store_agent(&first).unwrap(),
        CredentialBackendKind::OsKeyring
    );
    assert_eq!(first_slot.load_agent(first_id).unwrap(), first);
    assert_eq!(
        fresh_slot.store_agent(&fresh).unwrap(),
        CredentialBackendKind::OsKeyring
    );
    let opened_again =
        CredentialManager::for_agent(&paths, CredentialPolicy::OsKeyringOnly, fresh_id);
    assert_eq!(opened_again.load_agent(fresh_id).unwrap(), fresh);
    assert_ne!(opened_again.load_agent(fresh_id).unwrap(), admin_token);
    assert!(!paths.secret_file.exists());
    assert!(!first_slot.secret_file_path().exists());
    assert!(!fresh_slot.secret_file_path().exists());
    let check_child = |id: CredentialId, present: bool| {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "isolated_native_keyring_read_child", "--ignored"])
            .env("MNEMOSYNE_SYNTHETIC_KEYRING_DIR", &paths.data_dir)
            .env("MNEMOSYNE_SYNTHETIC_KEYRING_SELECTOR", id.0.to_string())
            .env(
                "MNEMOSYNE_SYNTHETIC_KEYRING_EXPECTED",
                if present { "present" } else { "absent" },
            )
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed")
        );
    };
    check_child(fresh_id, true);
    assert_eq!(opened_again.load_agent(fresh_id).unwrap(), fresh);

    let next_admin = admin.rotate(CredentialBackendKind::OsKeyring).unwrap();
    assert_ne!(next_admin, admin_token);
    assert_eq!(
        admin
            .load(Some(CredentialBackendKind::OsKeyring))
            .unwrap()
            .0,
        next_admin
    );
    first_slot.revoke(CredentialBackendKind::OsKeyring).unwrap();
    assert!(matches!(
        first_slot.load_agent(first_id),
        Err(PlatformError::CredentialNotFound(_))
    ));
    assert_eq!(opened_again.load_agent(fresh_id).unwrap(), fresh);
    fresh_slot.revoke(CredentialBackendKind::OsKeyring).unwrap();
    assert!(matches!(
        opened_again.load_agent(fresh_id),
        Err(PlatformError::CredentialNotFound(_))
    ));
    assert_eq!(
        admin
            .load(Some(CredentialBackendKind::OsKeyring))
            .unwrap()
            .0,
        next_admin
    );
    check_child(fresh_id, false);
    admin.revoke(CredentialBackendKind::OsKeyring).unwrap();
    assert!(matches!(
        admin.load(Some(CredentialBackendKind::OsKeyring)),
        Err(PlatformError::CredentialNotFound(_))
    ));
    drop(cleanup);
}

#[test]
#[ignore = "child of the explicitly authorized isolated native keyring test"]
fn isolated_native_keyring_read_child() {
    use mnemosyne_protocol::identity::CredentialId;

    let data = PathBuf::from(env::var_os("MNEMOSYNE_SYNTHETIC_KEYRING_DIR").unwrap());
    let leaf = data
        .parent()
        .and_then(std::path::Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap();
    assert!(leaf.starts_with("mnemosyne-pal-synthetic-os-keyring-"));
    assert_eq!(
        data.file_name().and_then(|name| name.to_str()),
        Some("data")
    );
    let id = CredentialId(
        Uuid::parse_str(&env::var("MNEMOSYNE_SYNTHETIC_KEYRING_SELECTOR").unwrap()).unwrap(),
    );
    let paths = resolve_and_prepare_paths(Some(&data), None).unwrap();
    let manager = CredentialManager::for_agent(&paths, CredentialPolicy::OsKeyringOnly, id);
    match env::var("MNEMOSYNE_SYNTHETIC_KEYRING_EXPECTED")
        .unwrap()
        .as_str()
    {
        "present" => assert!(manager.load_agent(id).is_ok()),
        "absent" => assert!(matches!(
            manager.load_agent(id),
            Err(PlatformError::CredentialNotFound(_))
        )),
        _ => panic!("invalid expected synthetic slot state"),
    }
}

#[test]
fn exact_unissued_agent_file_cleanup_leaves_other_synthetic_slots_alone() {
    use mnemosyne_platform::credentials::agent_credential_id;
    let temp = TempDirGuard::new("unissued-agent-file");
    let paths = resolve_and_prepare_paths(Some(&temp.0.join("data")), None).unwrap();
    let admin = CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly);
    let (admin_token, backend) = admin.initialize_or_rotate(true).unwrap();
    let first = SecretToken::generate_agent().unwrap();
    let neighboring = SecretToken::generate_agent().unwrap();
    let first_id = agent_credential_id(&first.agent_verifier());
    let neighbor_id = agent_credential_id(&neighboring.agent_verifier());
    let first_slot =
        CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, first_id);
    let neighbor =
        CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, neighbor_id);
    first_slot.store_agent_at(&first, backend).unwrap();
    neighbor.store_agent_at(&neighboring, backend).unwrap();
    CredentialManager::cleanup_unissued_agent(&paths, first_id, backend).unwrap();
    assert!(first_slot.load_agent(first_id).is_err());
    CredentialManager::cleanup_unissued_agent(&paths, first_id, backend).unwrap();
    assert_eq!(neighbor.load_agent(neighbor_id).unwrap(), neighboring);
    assert_eq!(admin.load(Some(backend)).unwrap().0, admin_token);
}
