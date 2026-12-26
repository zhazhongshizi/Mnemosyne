//! P0 uses only brand-new synthetic files. The rehearsal never accepts external paths.
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS as STEPS, IsolatedTempDir, apply_migrations, inspect_health,
};
use rusqlite::{Connection, types::Value};
use std::{fs, path::Path};
const SIX: [&str; 6] = [
    "memories",
    "memory_revisions",
    "memory_checkpoints",
    "memory_checkpoint_refs",
    "memory_write_receipts",
    "memory_audit_events",
];
fn db(p: &Path) -> Connection {
    let c = Connection::open(p).unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    c
}
fn twelve(c: &mut Connection) {
    apply_migrations(c, &STEPS[..12]).unwrap();
    c.execute_batch("BEGIN;
      INSERT INTO identity_projects VALUES('p','synthetic',1);
      INSERT INTO identity_principals VALUES('a','agent',1);
      INSERT INTO identity_agents VALUES('a','agent','agent');
      INSERT INTO identity_agent_credentials VALUES('cred','a',zeroblob(32),'os_keyring',1,3,3);
      INSERT INTO memories VALUES('p','m','decision','active',1),('p','k','working','active',1);
      INSERT INTO memory_revisions VALUES('p','m',1,'合成','实验数据','[]',NULL,NULL,'a','agent','ss','user','unverified',2,'active'),
      ('p','k',1,'checkpoint','not an approval','[]',NULL,NULL,'a','agent','ss','user','unverified',2,'active');
      INSERT INTO memory_checkpoints VALUES(1,'p','k');
      INSERT INTO memory_checkpoint_refs VALUES('p','k','m',1);
      INSERT INTO memory_write_receipts VALUES('p','a','memory_write','key',zeroblob(32),'m',1,2,5);
      INSERT INTO memory_audit_events VALUES(1,'p','m',1,'a','memory_write',2);
      COMMIT;").unwrap();
}
fn rows(c: &Connection, q: &str) -> Vec<Vec<Value>> {
    let mut s = c.prepare(q).unwrap();
    let n = s.column_count();
    s.query_map([], |r| (0..n).map(|i| r.get(i)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}
fn snap(c: &Connection, seven: bool) -> Vec<Vec<Vec<Value>>> {
    let mut tables = SIX.to_vec();
    if seven {
        tables.push("protected_write_outcomes");
    }
    tables.iter().map(|t|{
      let cols=if *t=="memory_write_receipts"&&!seven{"project_id,principal_id,operation,idempotency_key,request_digest,memory_id,revision,committed_at_ms,expires_at_ms"} else {"*"};
      rows(c,&format!("SELECT {cols} FROM {t} ORDER BY 1,2,3"))
    }).collect()
}
fn seed_protected(c: &Connection) {
    c.execute_batch("INSERT INTO project_write_protection VALUES('p',1);
    INSERT INTO project_write_permits VALUES('permit','rq',zeroblob(32),'p','a','cred',1,1,'ss',1,2,2,1,1,1,4,4,1,4,'expired',3);
    INSERT INTO project_write_permit_ops VALUES('permit','memory_write',1,1);
    INSERT INTO protected_write_keys VALUES('p','a','memory_write',zeroblob(32));
    INSERT INTO protected_write_outcomes VALUES('p','a','memory_write',zeroblob(32),'permit',4,2);").unwrap();
}
#[test]
fn sealed_v12_copy_through_v13_and_v14_preserves_nonempty_business_records() {
    let temp = IsolatedTempDir::new("p0-history").unwrap();
    let source = temp.path().join("sealed.db");
    let mut c = db(&source);
    twelve(&mut c);
    let before = snap(&c, false);
    assert_eq!(
        before.iter().map(Vec::len).collect::<Vec<_>>(),
        [2, 2, 1, 1, 1, 1]
    );
    drop(c);
    let original = fs::read(&source).unwrap();
    let path = temp.path().join("rehearsal.db");
    fs::copy(&source, &path).unwrap();
    let mut c = db(&path);
    assert_eq!(
        apply_migrations(&mut c, &STEPS[..13])
            .unwrap()
            .applied_versions,
        [13]
    );
    assert_eq!(before, snap(&c, false));
    assert_eq!(
        rows(&c, "SELECT permit_id FROM memory_write_receipts"),
        vec![vec![Value::Null]]
    );
    assert!(rows(&c, "SELECT key_mac FROM protected_write_outcomes").is_empty());
    seed_protected(&c);
    let seven = snap(&c, true);
    assert_eq!(seven[6].len(), 1);
    drop(c);
    let mut c = db(&path);
    assert_eq!(
        apply_migrations(&mut c, STEPS).unwrap().applied_versions,
        [14]
    );
    drop(c);
    let mut c = db(&path);
    assert!(
        apply_migrations(&mut c, STEPS)
            .unwrap()
            .applied_versions
            .is_empty()
    );
    assert_eq!(before, snap(&c, false));
    assert_eq!(seven, snap(&c, true));
    assert_eq!(
        rows(&c, "SELECT credential_kind FROM identity_agent_credentials"),
        vec![vec![Value::Text("legacy".into())]]
    );
    assert!(rows(&c, "SELECT credential_id FROM identity_reader_bindings").is_empty());
    let health = inspect_health(&c).unwrap();
    assert!(health.integrity_ok);
    assert_eq!(health.foreign_key_violations, 0);
    assert_eq!(health.user_version, 14);
    assert_eq!(fs::read(&source).unwrap(), original);
}
#[test]
fn v14_late_ddl_failure_preserves_v13_and_retry_needs_no_restore() {
    let temp = IsolatedTempDir::new("p0-history-rollback").unwrap();
    let path = temp.path().join("copy.db");
    let mut c = db(&path);
    twelve(&mut c);
    apply_migrations(&mut c, &STEPS[..13]).unwrap();
    seed_protected(&c);
    let before = snap(&c, true);
    let prior = rows(&c, "SELECT * FROM schema_migrations ORDER BY version");
    c.execute_batch("CREATE TABLE identity_reader_bindings (synthetic_collision INTEGER)")
        .unwrap();
    assert!(apply_migrations(&mut c, STEPS).is_err());
    drop(c);
    let mut c = db(&path);
    assert_eq!(
        rows(&c, "PRAGMA user_version"),
        vec![vec![Value::Integer(13)]]
    );
    assert_eq!(
        rows(&c, "SELECT * FROM schema_migrations ORDER BY version"),
        prior
    );
    assert!(rows(&c,"SELECT 1 FROM pragma_table_info('identity_agent_credentials') WHERE name='credential_kind'").is_empty());
    assert!(
        rows(
            &c,
            "SELECT 1 FROM sqlite_schema WHERE name='identity_open_by_expiry'"
        )
        .is_empty()
    );
    assert_eq!(snap(&c, true), before);
    c.execute_batch("DROP TABLE identity_reader_bindings")
        .unwrap();
    assert_eq!(
        apply_migrations(&mut c, STEPS).unwrap().applied_versions,
        [14]
    );
}
#[test]
fn corrupt_ledger_foreign_lineage_or_future_version_rejected_before_new_migration() {
    for injection in [
        "UPDATE schema_migrations SET name='wrong' WHERE version=3",
        "PRAGMA application_id=17",
        "PRAGMA user_version=777",
    ] {
        let temp = IsolatedTempDir::new("p0-invalid-history").unwrap();
        let mut c = db(&temp.path().join("copy.db"));
        twelve(&mut c);
        c.execute_batch(injection).unwrap();
        let before = snap(&c, false);
        let meta = rows(&c, "SELECT * FROM schema_migrations ORDER BY version");
        assert!(apply_migrations(&mut c, STEPS).is_err());
        assert_eq!(snap(&c, false), before);
        assert_eq!(
            meta,
            rows(&c, "SELECT * FROM schema_migrations ORDER BY version")
        );
    }
}
