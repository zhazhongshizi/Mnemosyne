use super::*;
use mnemosyne_platform::{fs_sec::open_configuration_lock, resolve_and_prepare_paths};
use mnemosyne_protocol::overview::OverviewBackend;

struct Fixture {
    base: PathBuf,
    lock: fs::File,
    key: String,
    query: Query,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
        let _ = fs::remove_dir_all(&self.base);
    }
}
impl Fixture {
    fn held(&self) -> HeldLockRef<'_> {
        HeldLockRef {
            file: &self.lock,
            key: &self.key,
        }
    }
    fn new(first: Kind) -> Self {
        Self::under(first, std::env::temp_dir())
    }

    fn under(first: Kind, root: PathBuf) -> Self {
        let base = root.join(format!("mnem-pair-{}", Uuid::new_v4()));
        ensure_private_dir(&base).unwrap();
        let base = fs::canonicalize(base).unwrap();
        let data = base.join("data");
        let rt = base.join("runtime");
        let root = base.join("项目");
        let paths = resolve_and_prepare_paths(Some(&data), Some(&rt)).unwrap();
        ensure_private_dir(&data.join("agent-credentials")).unwrap();
        ensure_private_dir(&root).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            root.join(".git/info/exclude"),
            "/.codex/config.toml\n/.agents/plugins/mnem-r/\n",
        )
        .unwrap();
        let q = Query {
            version: 1,
            data_dir: data.to_str().unwrap().into(),
            runtime_dir: rt.to_str().unwrap().into(),
            workspace_root: root.to_str().unwrap().into(),
            expected_instance: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
            backend: OverviewBackend::File,
        };
        let lock = open_configuration_lock(&data).unwrap();
        lock.try_lock().unwrap();
        let key = managed_key(&data.join("workspace-config.lock"), false).unwrap();
        let selector = slot(&q);
        let (client, delivery, _) = layout(first).unwrap();
        let opts = super::super::Options {
            limits: crate::BridgeLimits {
                idle_timeout_secs: Some(60),
                max_runtime_secs: None,
                exit_on_auth_failure: true,
            },
            action: super::super::Action::Apply,
            root: root.clone(),
            workspace_id: q.workspace_id,
            project_id: q.project_id,
            client,
            role: Role::Read,
            export_dir: None,
            agent_credential: Some(selector.to_string()),
            confirm: true,
        };
        let mut target = Target::open(&root, Some(&data), Some(&rt)).unwrap();
        target.delivery = delivery;
        let packet = super::super::render_reader_files_for_selector(
            &data,
            &rt,
            first,
            selector,
            &[
                "--idle-timeout-secs".into(),
                "60".into(),
                "--exit-on-auth-failure".into(),
            ],
        )
        .unwrap();
        install::apply(
            &opts,
            &target,
            adapters::layout(delivery, Role::Read),
            &packet,
            mnemosyne_protocol::identity::PrincipalId(q.principal_id),
        )
        .unwrap();
        assert_eq!(paths.data_dir, data);
        Self {
            base,
            lock,
            key,
            query: q,
        }
    }
}

fn slot(q: &Query) -> Uuid {
    let selector = Uuid::new_v4();
    write_private_file_atomic(
        &Path::new(&q.data_dir)
            .join("agent-credentials")
            .join(format!("{selector}.token")),
        b"opaque-test-slot",
    )
    .unwrap();
    selector
}

#[tokio::test]
async fn both_orders_conversion_add_replace_remove_preserve_peer_and_reconcile() {
    for (first, second) in [
        (Kind::Codex, Kind::Antigravity),
        (Kind::Antigravity, Kind::Codex),
    ] {
        let f = Fixture::new(first);
        let q = &f.query;
        let data = Path::new(&q.data_dir);
        let mut other = q.clone();
        other.principal_id = Uuid::new_v4();
        preflight_add(
            &other,
            second,
            tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();
        let convert = stage(f.held(), q, first, Edit::Convert, Uuid::new_v4()).unwrap();
        let saved = serde_json::to_vec(&convert).unwrap();
        let convert: Staged = serde_json::from_slice(&saved).unwrap();
        let one = publish(f.held(), q, &convert).unwrap();
        assert_eq!(one, publish(f.held(), q, &convert).unwrap());
        assert!(require_legacy_or_absent(data).is_err());
        let peer = inspect_member(q, first).unwrap();
        assert!(inspect_member(q, second).is_err());
        let add = stage(
            f.held(),
            &other,
            second,
            Edit::Add(slot(&other)),
            Uuid::new_v4(),
        )
        .unwrap();
        let two = publish(f.held(), &other, &add).unwrap();
        assert_eq!(two.members.len(), 2);
        assert_eq!(two, publish(f.held(), &other, &add).unwrap());
        assert_eq!(peer, inspect_member(q, first).unwrap());
        assert!(
            stage(
                f.held(),
                &other,
                second,
                Edit::Add(slot(&other)),
                Uuid::new_v4()
            )
            .is_err()
        );
        assert!(
            stage(
                f.held(),
                &other,
                second,
                Edit::Replace(peer.selector),
                Uuid::new_v4()
            )
            .is_err()
        );
        let new = slot(&other);
        let replace = stage(f.held(), &other, second, Edit::Replace(new), Uuid::new_v4()).unwrap();
        let after = publish(f.held(), &other, &replace).unwrap();
        assert_eq!(after, publish(f.held(), &other, &replace).unwrap());
        assert_eq!(new, inspect_member(&other, second).unwrap().selector);
        assert_eq!(peer, inspect_member(q, first).unwrap());
        let remove = stage(f.held(), &other, second, Edit::Remove, Uuid::new_v4()).unwrap();
        let after = publish(f.held(), &other, &remove).unwrap();
        assert_eq!(after.members, vec![peer.clone()]);
        assert_eq!(after, publish(f.held(), &other, &remove).unwrap());
        assert_eq!(peer, inspect_member(q, first).unwrap());
        assert!(stage(f.held(), q, first, Edit::Remove, Uuid::new_v4()).is_err());
    }
}

fn convert(f: &Fixture, first: Kind) -> Member {
    let p = stage(f.held(), &f.query, first, Edit::Convert, Uuid::new_v4()).unwrap();
    publish(f.held(), &f.query, &p).unwrap().members.remove(0)
}

#[test]
fn managed_bridge_rejects_swapped_selector_argv_missing_marker_and_replaced_slot() {
    let f = Fixture::new(Kind::Codex);
    let q = &f.query;
    let m = convert(&f, Kind::Codex);
    let data = Path::new(&q.data_dir);
    let rt = Path::new(&q.runtime_dir);
    let id = m.selector.to_string();
    let mut args = vec![
        "--data-dir",
        &q.data_dir,
        "--runtime-dir",
        &q.runtime_dir,
        "--credential-backend",
        "file",
        "mcp",
        "--agent-credential",
        &id,
        "--managed-client",
        "codex",
    ];
    args.extend(m.extra_args.iter().map(String::as_str));
    let check = |client, selector, argv: &[&str]| {
        check_bridge(
            data,
            Some(rt),
            client,
            selector,
            argv.iter().map(std::ffi::OsString::from),
            |_, _, _| Ok(q.clone()),
        )
    };
    let client = Some(Client::Codex);
    assert!(check(client, m.selector, &args).is_ok());
    assert!(check(None, m.selector, &args).is_err());
    assert!(check(client, m.selector, &args[0..9]).is_err());
    assert!(check(Some(Client::Antigravity), m.selector, &args).is_err());
    assert!(check(client, Uuid::new_v4(), &args).is_err());
    let mut bad = args.clone();
    bad[5] = "auto";
    assert!(check(client, m.selector, &bad).is_err());
    let slot = data
        .join("agent-credentials")
        .join(format!("{}.token", m.selector));
    write_private_file_atomic(&slot, b"opaque-test-slot").unwrap();
    assert!(check(client, m.selector, &args).is_err());
}

#[test]
fn interrupted_conversion_and_second_plugin_file_complete_only_owned_objects() {
    let f = Fixture::new(Kind::Codex);
    let q = &f.query;
    let t = target(q).unwrap();
    let d = &t.paths.data_dir;
    let p = stage(f.held(), q, Kind::Codex, Edit::Convert, Uuid::new_v4()).unwrap();
    p.publish_record(&t, &f.held()).unwrap();
    assert!(inspect_member(q, Kind::Codex).is_err());
    assert!(require_legacy_or_absent(d).is_err());
    publish(f.held(), q, &p).unwrap();
    let peer = inspect_member(q, Kind::Codex).unwrap();
    let other = Query {
        principal_id: Uuid::new_v4(),
        ..q.clone()
    };
    let kind = Kind::Antigravity;
    let add = stage(f.held(), &other, kind, Edit::Add(slot(q)), Uuid::new_v4()).unwrap();
    let names = layout(kind).unwrap().2;
    let staging = stage_dir(&t, add.operation_id);
    assert!(!parent(&t, kind).unwrap().exists());
    add.publish_add_metadata(&t, &f.held()).unwrap();
    fs::hard_link(staging.join("0"), t.root.join(names[0])).unwrap();
    assert!(!t.root.join(names[1]).exists());
    let after = publish(f.held(), &other, &add).unwrap();
    assert_eq!(peer, inspect_member(q, Kind::Codex).unwrap());
    let replacement = stage(
        f.held(),
        &other,
        kind,
        Edit::Replace(slot(q)),
        Uuid::new_v4(),
    )
    .unwrap();
    let manifest = t.root.join(names[1]);
    let old = t.root.join(".git").join("original");
    let staged = d.join("unexpected");
    fs::rename(&manifest, &old).unwrap();
    write_private_file_atomic(&staged, &fs::read(&old).unwrap()).unwrap();
    fs::rename(staged, &manifest).unwrap();
    assert!(publish(f.held(), &other, &replacement).is_err());
    assert_eq!(read(d).unwrap(), after);
    assert_eq!(peer, inspect_member(q, Kind::Codex).unwrap());
    fs::remove_file(&manifest).unwrap();
    fs::rename(&old, &manifest).unwrap();
    replacement.publish_files(&t, &f.held()).unwrap();
    assert!(inspect_member(&other, kind).is_err());
    publish(f.held(), &other, &replacement).unwrap();
    assert_eq!(peer, inspect_member(q, Kind::Codex).unwrap());
    let remove = stage(f.held(), &other, kind, Edit::Remove, Uuid::new_v4()).unwrap();
    fs::remove_file(manifest).unwrap();
    publish(f.held(), &other, &remove).unwrap();
    assert_eq!(peer, inspect_member(q, Kind::Codex).unwrap());
}

#[test]
fn reject_conflicting_envelopes_before_delivery_and_preserve_drift_on_removal() {
    let f = Fixture::new(Kind::Antigravity);
    let q = &f.query;
    let data = Path::new(&q.data_dir);
    let m = convert(&f, Kind::Antigravity);
    let other = Query {
        principal_id: Uuid::new_v4(),
        ..q.clone()
    };
    let add = stage(
        f.held(),
        &other,
        Kind::Codex,
        Edit::Add(slot(q)),
        Uuid::new_v4(),
    )
    .unwrap();
    let after = publish(f.held(), &other, &add).unwrap();
    let (_, raw, _) = raw_record(data).unwrap();
    assert!(serde_json::from_slice::<Receipt>(&raw).is_err());
    for op in 0..5 {
        let mut doc: Envelope = serde_json::from_slice(&raw).unwrap();
        match op {
            0 => doc.members.swap(0, 1),
            1 => doc.members[1].selector = doc.members[0].selector,
            2 => doc.members[1].principal_id = doc.members[0].principal_id,
            3 => doc.members[1].extra_args.push("--admin-probe".to_owned()),
            _ => doc.members[1].receipt.role = Role::Write,
        }
        assert!(parse(&serde_json::to_vec(&doc).unwrap()).is_err());
    }
    let remove = stage(f.held(), &other, Kind::Codex, Edit::Remove, Uuid::new_v4()).unwrap();
    let cfg = Path::new(&q.workspace_root).join(".codex/config.toml");
    fs::write(&cfg, b"user-owned change").unwrap();
    assert!(publish(f.held(), &other, &remove).is_err());
    assert_eq!(read(data).unwrap(), after);
    assert_eq!(fs::read(&cfg).unwrap(), b"user-owned change");
    let obs = inspect(q).unwrap();
    assert_eq!(obs.receipt_key, after.key);
    assert_eq!(obs.receipt_sha256, after.sha256);
    let first = &obs.members[0];
    assert!(
        !first.matched && first.client == Kind::Codex && first.principal_id == other.principal_id
    );
    let peer = &obs.members[1];
    assert!(
        peer.matched
            && peer.digest == m.delivery_sha256().unwrap()
            && peer.selector == m.selector
            && peer.slot_key == m.slot_key
    );
    assert_eq!(m, inspect_member(q, Kind::Antigravity).unwrap());
    fs::remove_file(cfg).unwrap();
    publish(f.held(), &other, &remove).unwrap();
    assert_eq!(m, inspect_member(q, Kind::Antigravity).unwrap());
}

#[test]
fn durable_plan_precedes_publication_and_can_be_reloaded_at_each_step() {
    let f = Fixture::new(Kind::Antigravity);
    let q = &f.query;
    let d = Path::new(&q.data_dir);
    let t = target(q).unwrap();
    let id = super::super::installed_reader(&t.root, d, &t.runtime, Kind::Antigravity).unwrap();
    let orig = record_id(&d.join(RECORD)).unwrap();
    let mut convert = plan(q, Kind::Antigravity, Change::Convert, id).unwrap();
    let orphan = stage_dir(&t, convert.operation_id);
    ensure_private_dir(&orphan).unwrap();
    let orphan_key = key(&orphan, true).unwrap();
    assert_eq!(record_id(&d.join(RECORD)).unwrap(), orig);
    assert!(apply(q, &mut convert, |_| Err("intent failure")).is_err());
    assert_eq!(record_id(&d.join(RECORD)).unwrap(), orig);
    apply(q, &mut convert, |_| Ok(())).unwrap();
    assert_eq!(key(&orphan, true).unwrap(), orphan_key);
    let other = Query {
        principal_id: Uuid::new_v4(),
        ..q.clone()
    };
    let added = slot(q);
    let replaced = slot(q);
    for (change, id) in [
        (Change::Add, added),
        (Change::Reissue, replaced),
        (Change::Remove, replaced),
    ] {
        let mut p = plan(&other, Kind::Codex, change, id).unwrap();
        assert!(p.matches(Kind::Codex, other.principal_id, change, Some(id)));
        assert!(!p.matches(
            Kind::Codex,
            other.principal_id,
            change,
            Some(Uuid::new_v4())
        ));
        assert!(!p.matches(Kind::Codex, q.principal_id, change, Some(id)));
        assert!(!p.matches(Kind::Antigravity, other.principal_id, change, Some(id)));
        assert!(!p.matches(Kind::Codex, other.principal_id, Change::Convert, Some(id)));
        let mut saved = Vec::new();
        apply(&other, &mut p, |p| {
            saved = serde_json::to_vec(p).unwrap();
            Ok(())
        })
        .unwrap();
        let mut p: Plan = serde_json::from_slice(&saved).unwrap();
        let actual = read(d).unwrap();
        apply(&other, &mut p, |_| Ok(())).unwrap();
        assert_eq!(actual, read(d).unwrap());
    }
}

#[cfg(windows)]
#[path = "../../../../crates/platform/tests/support/daily_base.rs"]
mod daily_base;

#[test]
fn unmarked_bridge_cannot_fall_back_when_a_v2_receipt_disappears_or_is_rolled_back() {
    use serde::{Serializer as _, ser::SerializeMap as _};
    const CASE: &str = "MNEMOSYNE_TEST_UNMARKED_BRIDGE";
    if let Ok(raw) = std::env::var(CASE) {
        let (q, id, other, other_id): (Query, Uuid, Query, Uuid) =
            serde_json::from_str(&raw).unwrap();
        // Verify this is an actual managed v2 target, even after damage
        // to the separate receipt, before checking the pre-conversion argv.
        assert_eq!(
            crate::daily::managed_target(
                Path::new(&q.data_dir),
                Path::new(&q.runtime_dir),
                Kind::Codex,
            )
            .unwrap(),
            q
        );
        let old = |q: &Query, selector: Uuid| {
            let id = selector.to_string();
            let argv = [
                "--data-dir",
                &q.data_dir,
                "--runtime-dir",
                &q.runtime_dir,
                "--credential-backend",
                "file",
                "mcp",
                "--agent-credential",
                &id,
                "--idle-timeout-secs",
                "60",
                "--exit-on-auth-failure",
            ];
            check_bridge(
                Path::new(&q.data_dir),
                Some(Path::new(&q.runtime_dir)),
                None,
                selector,
                argv.into_iter().map(std::ffi::OsString::from),
                crate::daily::managed_target,
            )
        };
        assert!(old(&other, other_id).is_ok());
        assert!(old(&q, id).is_err());
        println!("checked legacy bridge ownership");
        return;
    }

    // Match daily_park's trusted application base, including on Windows
    // where the system temporary directory can have untrusted ancestors.
    #[cfg(windows)]
    let root = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    #[cfg(unix)]
    let root = std::env::temp_dir();
    let f = Fixture::under(Kind::Codex, root);
    let other = Fixture::new(Kind::Antigravity);
    let q = &f.query;
    let data = Path::new(&q.data_dir);
    let record = data.join(RECORD);
    let v1 = fs::read(&record).unwrap();
    let member = convert(&f, Kind::Codex);
    let other_id = super::super::installed_reader(
        Path::new(&other.query.workspace_root),
        Path::new(&other.query.data_dir),
        Path::new(&other.query.runtime_dir),
        Kind::Antigravity,
    )
    .unwrap();
    let home = f.base.join("home");
    let app = home.join("Library").join("Application Support");
    let profile = app.join("mnemosyne-daily");
    ensure_private_dir(app.parent().unwrap()).unwrap();
    #[cfg(windows)]
    daily_base::create_user_base(&app);
    #[cfg(unix)]
    ensure_private_dir(&app).unwrap();
    ensure_private_dir(&profile).unwrap();
    let paths = resolve_and_prepare_paths(Some(data), Some(Path::new(&q.runtime_dir))).unwrap();
    write_private_file_atomic(&paths.lock_file, b"synthetic lock").unwrap();
    let pins = crate::daily::Pins {
        app_base: key(&app, true).unwrap(),
        profile_dir: key(&profile, true).unwrap(),
        data: key(data, true).unwrap(),
        runtime_base: key(Path::new(&q.runtime_dir), true).unwrap(),
        runtime_dir: key(&paths.runtime_dir, true).unwrap(),
        daemon_lock: key(&paths.lock_file, false).unwrap(),
        workspace: key(Path::new(&q.workspace_root), true).unwrap(),
    };
    // The protected roster parser requires canonical field order.
    let mut raw = Vec::new();
    let mut encoder = serde_json::Serializer::new(&mut raw);
    let mut roster = encoder.serialize_map(None).unwrap();
    roster.serialize_entry("version", &2).unwrap();
    roster.serialize_entry("data_dir", &q.data_dir).unwrap();
    roster
        .serialize_entry("runtime_dir", &q.runtime_dir)
        .unwrap();
    roster.serialize_entry("backend", &q.backend).unwrap();
    roster
        .serialize_entry("expected_instance", &q.expected_instance)
        .unwrap();
    roster.serialize_entry("project_id", &q.project_id).unwrap();
    roster
        .serialize_entry("workspace_id", &q.workspace_id)
        .unwrap();
    roster
        .serialize_entry("workspace_root", &q.workspace_root)
        .unwrap();
    roster.serialize_entry("pins", &pins).unwrap();
    roster
        .serialize_entry(
            "members",
            &serde_json::json!([{"client":"codex","principal_id":q.principal_id}]),
        )
        .unwrap();
    roster.end().unwrap();
    write_private_file_atomic(&profile.join("target-v1.json"), &raw).unwrap();
    let verify = || {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("LOCALAPPDATA", &app)
            .env("XDG_DATA_HOME", &app)
            .env_remove(mnemosyne_platform::ENV_AUTH_TOKEN_VAR)
            .env(
                CASE,
                serde_json::to_string(&(q, member.selector, &other.query, other_id)).unwrap(),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .contains("checked legacy bridge ownership"),
            "isolated bridge check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    fs::remove_file(&record).unwrap();
    verify();
    write_private_file_atomic(&record, &v1).unwrap();
    verify();
}
