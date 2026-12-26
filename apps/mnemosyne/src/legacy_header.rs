//! Operator triage only. The on-disk header can never attest the migration ledger,
//! enrollment, or permission to open the database, even when this observation succeeds.
use mnemosyne_platform::{
    ResolvedPaths,
    fs_sec::daily::{
        inspect_existing_database_key, read_existing_database_header,
        read_private_single_link_with_identity,
    },
    lock::HeldExistingLock,
    paths::existing_explicit_paths,
    workspace::{managed_key, validate_local_path},
};
use serde::Deserialize;
use std::{fs, path::Path, process::ExitCode};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    instance_id: Uuid,
    data_dir_id: String,
    failures: Vec<serde_json::Value>,
}

fn clean_names(dir: &Path, runtime: bool) -> Result<(), &'static str> {
    let items = fs::read_dir(dir).map_err(|_| "unknown_layout")?;
    for item in items {
        let name = item.map_err(|_| "unknown_layout")?.file_name();
        let n = name.to_str().ok_or("unknown_layout")?;
        let allowed = if runtime {
            matches!(n, "shutdown.json" | "auth.token")
        } else {
            matches!(
                n,
                "daemon.lock" | "mnemosyne.db" | "agent-credentials" | "workspace-config.lock"
            ) || n
                .strip_prefix("workspace-role-")
                .and_then(|v| v.strip_suffix(".json"))
                .is_some_and(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                })
        };
        if !allowed {
            return Err("unknown_layout_or_active_state");
        }
    }
    Ok(())
}

fn snapshot(p: &ResolvedPaths, base: &Path, id: Uuid) -> Result<[String; 6], &'static str> {
    clean_names(&p.data_dir, false)?;
    clean_names(&p.runtime_dir, true)?;
    let (receipt_key, bytes, digest) =
        read_private_single_link_with_identity(&p.runtime_dir.join("shutdown.json"), 8192)
            .map_err(|_| "missing_or_unsafe_receipt")?;
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| "invalid_receipt")?;
    if receipt.instance_id != id
        || receipt.data_dir_id != p.data_dir_id
        || !receipt.failures.is_empty()
    {
        return Err("shutdown_not_confirmed");
    }
    Ok([
        managed_key(&p.data_dir, true).map_err(|_| "unsafe_root")?,
        managed_key(base, true).map_err(|_| "unsafe_root")?,
        managed_key(&p.runtime_dir, true).map_err(|_| "unsafe_root")?,
        inspect_existing_database_key(&p.data_dir, &p.db_file).map_err(|_| "unsafe_database")?,
        receipt_key,
        digest,
    ])
}
fn observe(data: &Path, base: &Path, id: Uuid) -> Result<u32, &'static str> {
    if id.is_nil() {
        return Err("invalid_instance");
    }
    for d in [data, base] {
        validate_local_path(d).map_err(|_| "unsafe_root")?;
        managed_key(d, true).map_err(|_| "unsafe_root")?;
    }
    let p = existing_explicit_paths(data, base).map_err(|_| "missing_or_unsafe_root")?;
    let base = fs::canonicalize(base).map_err(|_| "unsafe_root")?;
    if p.data_dir.starts_with(&base) || base.starts_with(&p.data_dir) {
        return Err("overlapping_roots");
    }
    let lock_key = managed_key(&p.lock_file, false).map_err(|_| "lock_unverified")?;
    let mut lock = HeldExistingLock::try_lock_exclusive(&p.lock_file, &lock_key)
        .map_err(|_| "lock_unverified")?;
    if lock
        .read_diagnostic()
        .map_err(|_| "lock_unverified")?
        .instance_id
        != id
    {
        return Err("instance_mismatch");
    }
    let before = snapshot(&p, &base, id)?;
    let header = read_existing_database_header(&p.data_dir, &p.db_file, &before[3])
        .map_err(|_| "unsafe_database")?;
    if header[..16] != *b"SQLite format 3\0" || header[68..72] != *b"MNEM" {
        return Err("foreign_database");
    }
    let version = u32::from_be_bytes([header[60], header[61], header[62], header[63]]);
    if !matches!(version, 12..=14) {
        return Err("unsupported_header");
    }
    if snapshot(&p, &base, id)? != before
        || !lock.verify_unchanged()
        || lock
            .read_diagnostic()
            .map_err(|_| "lock_unverified")?
            .instance_id
            != id
    {
        return Err("observations_changed");
    }
    Ok(version)
}

pub(super) fn run(data: Option<&Path>, base: Option<&Path>, id: Uuid, json: bool) -> ExitCode {
    let observation = data
        .zip(base)
        .ok_or("explicit_roots_required")
        .and_then(|(d, r)| observe(d, r, id));
    let (header, reason, exit) = match observation {
        Ok(v) => (Some(v), "header_only", 3),
        Err("explicit_roots_required" | "invalid_instance") => (None, "invalid_input", 2),
        Err(e) => (None, e, 1),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"version":1,"header_version":header,"result":reason,"admission":"not_granted","ledger":"not_checked","daily_handoff":"not_checked"})
        );
    } else if let Some(v) = header {
        println!(
            "SQLite main-image header: v{v}. Ledger and daily handoff NOT CHECKED; no admission."
        );
    } else {
        println!("No trustworthy header observation: {reason}. No admission.");
    }
    ExitCode::from(exit)
}
