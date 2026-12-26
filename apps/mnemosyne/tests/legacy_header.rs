//! Black-box tests of the installed CLI shape; all handles target our new fixture only.
use mnemosyne_platform::{
    DataDirLock, ensure_private_dir, resolve_and_prepare_paths, write_private_file_atomic,
    write_shutdown_outcome,
};
use mnemosyne_protocol::ShutdownOutcome;
use std::{fs, path::Path, process::Command};
use uuid::Uuid;
fn run(d: &Path, r: &Path, i: Uuid) -> (i32, serde_json::Value) {
    let o = Command::new(env!("CARGO_BIN_EXE_mnemosyne"))
        .arg("--data-dir")
        .arg(d)
        .arg("--runtime-dir")
        .arg(r)
        .args([
            "--json",
            "legacy-header",
            "--expect-instance",
            &i.to_string(),
        ])
        .output()
        .unwrap();
    assert!(o.stderr.is_empty(), "{:?}", o.stderr);
    let s = String::from_utf8(o.stdout).unwrap();
    assert!(!s.contains("SENTINEL") && !s.contains(&i.to_string()));
    let j: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert_eq!(j["admission"], "not_granted");
    (o.status.code().unwrap(), j)
}
fn files(p: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let mut v: Vec<_> = fs::read_dir(p)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name(), fs::read(e.path()).unwrap())
        })
        .collect();
    v.sort();
    v
}
#[test]
fn real_cli_static_hint_requires_clean_existing_lock_and_does_not_touch_layout() {
    let root = std::env::temp_dir().join(format!("mnemosyne-p0-SENTINEL-{}", Uuid::new_v4()));
    ensure_private_dir(&root).unwrap();
    // On macOS the system temp path may include /var -> /private/var.
    // This fixture uses the physical root; the CLI must still reject aliases.
    let root = fs::canonicalize(root).unwrap();
    let r = root.join("run");
    let d = root.join("data");
    let i = Uuid::new_v4();
    assert_eq!(run(&d, &r, i).0, 1);
    assert!(!d.exists() && !r.exists());
    let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
    let held = DataDirLock::try_acquire(&p.lock_file, i).unwrap();
    let mut h = [0u8; 100];
    h[..16].copy_from_slice(b"SQLite format 3\0");
    h[68..72].copy_from_slice(b"MNEM");
    h[60..64].copy_from_slice(&12u32.to_be_bytes());
    write_private_file_atomic(&p.db_file, &h).unwrap();
    write_shutdown_outcome(
        &p,
        &ShutdownOutcome {
            instance_id: i,
            data_dir_id: p.data_dir_id.clone(),
            failures: vec![],
        },
    )
    .unwrap();
    assert_eq!(run(&d, &r, i).0, 1);
    drop(held);
    for version in [12u32, 13, 14] {
        h[60..64].copy_from_slice(&version.to_be_bytes());
        fs::write(&p.db_file, h).unwrap();
        let before = (files(&p.data_dir), files(&p.runtime_dir));
        let (code, j) = run(&d, &r, i);
        assert_eq!(code, 3, "{j}");
        assert_eq!(j["header_version"], version);
        assert_eq!(j["ledger"], "not_checked");
        assert_eq!(j["daily_handoff"], "not_checked");
        assert_eq!(before, (files(&p.data_dir), files(&p.runtime_dir)));
    }
    #[cfg(unix)]
    {
        // Exercise the strict linked-ancestor rejection on an otherwise
        // valid stopped database, with each supplied root aliased separately.
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let before = (files(&p.data_dir), files(&p.runtime_dir));
        for (data, runtime) in [
            (alias.join("data"), r.clone()),
            (d.clone(), alias.join("run")),
        ] {
            let (code, j) = run(&data, &runtime, i);
            assert_eq!(code, 1, "{j}");
            assert_eq!(j["result"], "unsafe_root");
            assert!(j["header_version"].is_null());
        }
        assert_eq!(before, (files(&p.data_dir), files(&p.runtime_dir)));
        fs::remove_file(alias).unwrap();
    }
    for n in [
        "mnemosyne.db-wal",
        "mnemosyne.db-shm",
        "mnemosyne.db-journal",
        ".offline-recovery-witness-v1",
        "resume-pending-v1.json",
    ] {
        let f = p.data_dir.join(n);
        fs::write(&f, b"untouched").unwrap();
        let (code, j) = run(&d, &r, i);
        assert_eq!(code, 1);
        assert!(j["header_version"].is_null());
        assert_eq!(fs::read(&f).unwrap(), b"untouched");
        fs::remove_file(f).unwrap();
    }
    fs::write(&p.endpoint_file, b"SENTINEL").unwrap();
    assert_eq!(run(&d, &r, i).0, 1);
    fs::remove_file(&p.endpoint_file).unwrap();
    h[60..64].copy_from_slice(&15u32.to_be_bytes());
    fs::write(&p.db_file, h).unwrap();
    assert_eq!(run(&d, &r, i).1["result"], "unsupported_header");
    h[68..72].copy_from_slice(b"MNRV");
    fs::write(&p.db_file, h).unwrap();
    assert_eq!(run(&d, &r, i).1["result"], "foreign_database");
    assert_eq!(run(&d, &r, Uuid::new_v4()).0, 1);
    fs::remove_file(p.runtime_dir.join("shutdown.json")).unwrap();
    assert_eq!(run(&d, &r, i).0, 1);
    fs::remove_dir_all(root).unwrap();
}
