//! Explicit synthetic initialization or restart. Never infer permission from a
//! free lock. The child repeats the parent's snapshot check under the OS lock.
use super::*;
use crate::{
    DataDirLock, ENV_AUTH_TOKEN_VAR, LockDiagnosticMetadata,
    fs_sec::open_private_lock,
    lock::LockObservation,
    read_shutdown_outcome, verify_private_file,
    workspace::{managed_key, validate_local_path},
};
use std::io::Read;
use uuid::Uuid;

fn denied() -> PlatformError {
    PlatformError::InvalidArgument("checked startup conditions not met".into())
}

fn only(dir: &Path, allowed: &[&str]) -> Result<(), PlatformError> {
    for item in fs::read_dir(dir).map_err(|_| denied())? {
        let name = item.map_err(|_| denied())?.file_name();
        if !allowed.iter().any(|s| name == *s) {
            return Err(denied());
        }
    }
    Ok(())
}

fn snapshot(
    data: &Path,
    base: &Path,
    previous: Option<Uuid>,
    held: Option<&fs::File>,
) -> Result<(ResolvedPaths, String), PlatformError> {
    validate_local_path(data)?;
    validate_local_path(base)?;
    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return Err(denied());
    }
    let mut keys = vec![managed_key(data, true)?, managed_key(base, true)?];
    verify_private_dir(base)?;
    let p = observation_paths(data, base)?;
    let runtime = fs::canonicalize(base).map_err(|_| denied())?;
    if runtime.starts_with(&p.data_dir) || p.data_dir.starts_with(&runtime) || keys[0] == keys[1] {
        return Err(denied());
    }
    if let Some(id) = previous {
        if held.is_none() && DataDirLock::observe(&p.lock_file)? == LockObservation::Busy {
            return Err(PlatformError::AlreadyLocked(p.lock_file));
        }
        if id.is_nil() {
            return Err(denied());
        }
        verify_private_dir(&p.runtime_dir)?;
        only(
            &p.data_dir,
            &["daemon.lock", "mnemosyne.db", "agent-credentials"],
        )?;
        only(&p.runtime_dir, &["shutdown.json", "auth.token"])?;
        keys.extend([
            managed_key(&p.runtime_dir, true)?,
            managed_key(&p.lock_file, false)?,
            managed_key(&p.db_file, false)?,
            managed_key(&p.runtime_dir.join("shutdown.json"), false)?,
            managed_key(&p.secret_file, false)?,
        ]);
        if fs::symlink_metadata(&p.db_file)
            .map_err(|_| denied())?
            .len()
            < 100
            || !read_shutdown_outcome(&p, id)?.failures.is_empty()
        {
            return Err(denied());
        }
        // Diagnostics are a veto only, e.g. R1 has an old clean receipt
        // but another instance subsequently crashed under R2.
        let opened;
        let file = match held {
            Some(file) => file,
            None => {
                opened = open_private_lock(&p.lock_file, false)?;
                &opened
            }
        };
        let mut bytes = Vec::new();
        file.take(1025)
            .read_to_end(&mut bytes)
            .map_err(|_| denied())?;
        if bytes.len() > 1024
            || serde_json::from_slice::<LockDiagnosticMetadata>(&bytes)
                .map_err(|_| denied())?
                .instance_id
                != id
        {
            return Err(denied());
        }
        verify_private_file(&p.secret_file)?;
    } else {
        only(
            &p.data_dir,
            if held.is_some() {
                &["daemon.lock"]
            } else {
                &[]
            },
        )?;
        only(base, &[])?;
        if let Some(file) = held
            && file.metadata().map_err(|_| denied())?.len() != 0
        {
            return Err(denied());
        }
    }
    keys.push(p.data_dir_id.clone());
    let fingerprint = digest_hex(&Sha256::digest(keys.join("/")));
    Ok((p, fingerprint))
}

pub fn preflight(
    data: &Path,
    base: &Path,
    previous: Option<Uuid>,
) -> Result<String, PlatformError> {
    snapshot(data, base, previous, None).map(|(_, key)| key)
}

/// Only the daemon creates the lock and (for a new layout) the per-data directory.
pub fn acquire(
    data: &Path,
    base: &Path,
    previous: Option<Uuid>,
    expected: &str,
    id: Uuid,
) -> Result<(ResolvedPaths, DataDirLock), PlatformError> {
    let (p, key) = snapshot(data, base, previous, None)?;
    if key != expected {
        return Err(denied());
    }
    let lock = DataDirLock::acquire_checked(&p.lock_file, id, previous.is_none(), |held| {
        if snapshot(data, base, previous, Some(held))?.1 != expected {
            return Err(denied());
        }
        Ok(())
    })?;
    if previous.is_none() {
        ensure_private_dir(&p.runtime_dir)?;
    }
    Ok((p, lock))
}
