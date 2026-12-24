//! One actual installation root and two independently authenticated reader bridges.
use super::{
    daily_park::{SyntheticParkHarness, dir_snapshot, e3b_driver, isolate_env},
    *,
};
use mnemosyne_platform::workspace::managed_key;

#[path = "daily_e3d_recovery.rs"]
mod recovery;

fn daily(h: &SyntheticParkHarness, args: &[&str], expected: i32) -> Value {
    let started = std::time::Instant::now();
    let mut cmd = Command::new(bin_path());
    isolate_env(&mut cmd, &h.home);
    let out = cmd.args(["--json", "daily"]).args(args).output().unwrap();
    assert!(out.stderr.is_empty() && out.stdout.len() <= 8192);
    let raw = std::str::from_utf8(&out.stdout).unwrap();
    assert_eq!(raw.lines().count(), 1);
    for secret in ["SENTINEL", &h.project_id, &h.principal_id, &h.credential_id] {
        assert!(!raw.contains(secret));
    }
    let answer: Value = serde_json::from_str(raw).unwrap();
    eprintln!(
        "daily {args:?} {} ({:?})",
        answer["reason"],
        started.elapsed()
    );
    assert_eq!(out.status.code(), Some(expected), "{args:?} {answer}");
    answer
}

fn other(first: &str) -> &'static str {
    if first == "codex" {
        "antigravity"
    } else {
        "codex"
    }
}

fn enroll(h: &SyntheticParkHarness, first: &str) {
    daily(h, &["reissue", "--confirm"], 0);
    let snapshot = || {
        (
            dir_snapshot(&h.f),
            dir_snapshot(&h.w),
            dir_snapshot(&h.d.join("agent-credentials")),
        )
    };
    let before = snapshot();
    daily(h, &["add", "--client", other(first)], 0);
    assert!(snapshot() == before);
    daily(h, &["add", "--client", other(first), "--confirm"], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&h.profile).unwrap()).unwrap()["version"],
        2
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(h.d.join("workspace-config-v1.json")).unwrap())
            .unwrap()["version"],
        2
    );
    assert_eq!(daily(h, &["status"], 0)["version"], 2);
}

fn driver(h: &SyntheticParkHarness, first: &str, expected: &Value, action: &str) -> Value {
    e3b_driver(
        &h.home,
        &h.w,
        json!({
            "mode":"shared","action":action,"exe":bin_path(),"d":h.d,"r":h.r,"p":h.project_id,
            "w":h.w,"client":first,"dir":h.f,"rt":h.runtime_instance_dir(),
            "expected":expected,"reader":h.principal_id,"ws":h.workspace_id
        }),
    )
}

#[test]
fn shared_root_concurrent_blind_read_and_reissue() {
    let mut expected = Value::Null;
    let mut h = SyntheticParkHarness::build("codex", Some(&mut expected));
    enroll(&h, "codex");
    daily(&h, &["reissue", "--confirm"], 2);
    daily(&h, &["remove", "--confirm"], 2);
    let report = driver(&h, "codex", &expected, "rotate");
    assert_eq!(report["tools"], 6);
    assert_eq!(report["readers"], 2);
    h.stop_cleanly_for_teardown();
}

#[test]
#[ignore = "local E.3d three-generation synthetic acceptance with Node 24"]
fn two_readers_across_boots_and_revoke() {
    for first in ["antigravity", "codex"] {
        let mut expected = Value::Null;
        let mut h = SyntheticParkHarness::build(first, Some(&mut expected));
        enroll(&h, first);
        let db = h.d.join("mnemosyne.db");
        let key = managed_key(&db, false).unwrap();
        let files = dir_snapshot(&h.w);
        let slots = dir_snapshot(&h.d.join("agent-credentials"));
        let mut ids = Vec::new();
        let mut baseline = None;
        let mut audit = None;
        for n in 1..=3 {
            eprintln!("{first} first, boot {n}");
            let ep = h.read_live_endpoint().unwrap();
            let id = ep.instance_id.to_string();
            assert!(!ids.contains(&id));
            ids.push(id);
            assert_eq!(managed_key(&db, false).unwrap(), key);
            assert!(files == dir_snapshot(&h.w));
            assert!(slots == dir_snapshot(&h.d.join("agent-credentials")));
            let report = driver(&h, first, &expected, "read");
            assert_eq!(report["readers"], 2);
            assert_eq!(&report, baseline.get_or_insert(report.clone()));
            if n == 3 {
                break;
            }
            let auth = h.runtime_instance_dir().join("auth.token");
            let old = fs::read(&auth).unwrap();
            let pid = ep.pid;
            daily(&h, &["park", "--confirm"], 0);
            h.stop_cleanly_for_teardown();
            assert!(!super::daily_park::is_exact_pid_running(pid));
            assert!(h.handoff.exists());
            daily(&h, &["parked"], 0);
            let digest = driver(&h, first, &json!({"instances":ids}), "audit");
            assert_eq!(&digest, audit.get_or_insert(digest.clone()));
            daily(&h, &["resume", "--confirm"], 0);
            assert!(!h.handoff.exists() && !h.f.join("resume-pending-v1.json").exists());
            assert!(fs::read(&auth).unwrap() != old);
        }
        driver(&h, first, &expected, "revoke");
        daily(&h, &["remove", "--client", other(first), "--confirm"], 0);
        let pid = h.read_live_endpoint().unwrap().pid;
        daily(&h, &["park", "--confirm"], 0);
        h.stop_cleanly_for_teardown();
        assert!(!super::daily_park::is_exact_pid_running(pid));
        daily(&h, &["resume", "--confirm"], 0);
        driver(&h, first, &expected, "single");
        daily(&h, &["add", "--client", other(first), "--confirm"], 0);
        let again = driver(&h, first, &expected, "read");
        assert_ne!(again["identities"], baseline.unwrap()["identities"]);
        driver(&h, first, &expected, "cleanup");
        h.stop_cleanly_for_teardown();
        assert_eq!(
            fs::read_dir(h.d.join("agent-credentials")).unwrap().count(),
            0
        );
    }
}
