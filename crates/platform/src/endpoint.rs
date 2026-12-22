use std::{ffi::OsStr, fs, io::ErrorKind};

use mnemosyne_protocol::{
    ENDPOINT_SCHEMA_VERSION, EndpointMetadata, ProtocolError, ShutdownOutcome,
    check_version_compatibility,
};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    error::PlatformError,
    fs_sec::{read_private_file_checked, read_private_file_prefix, write_private_file_atomic},
    lock::DataDirLock,
    paths::{ResolvedPaths, compute_data_dir_id},
};

const MAX_ENDPOINT_FILE_BYTES: usize = 8 * 1024;

mod publication;
pub use publication::{PublicationPin, hold_publication, publication_is_live};

/// Atomically writes validated `EndpointMetadata` into `<runtime_dir>/endpoint.json`.
///
/// Enforces ADR-002 §3:
/// - Verifies `<runtime_dir>` has strict owner-only permissions/ACL.
/// - Validates schema version, protocol version, and `127.0.0.1` loopback address.
/// - Serializes structured metadata containing NO bearer token or secret material.
pub fn write_endpoint_atomic(
    paths: &ResolvedPaths,
    metadata: &EndpointMetadata,
) -> Result<(), PlatformError> {
    let json = encode_endpoint(paths, metadata)?;
    write_private_file_atomic(&paths.endpoint_file, &json)
}

/// Daemon publication. Keep the new object's guard across rename; callers
/// retain the previous one until this replacement succeeds.
pub fn publish_endpoint_atomic(
    paths: &ResolvedPaths,
    metadata: &EndpointMetadata,
) -> Result<Option<fs::File>, PlatformError> {
    if !matches!(
        metadata.credential_backend,
        mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile
            | mnemosyne_protocol::CredentialBackendKind::OsKeyring
    ) || metadata.credential_revoked
    {
        write_endpoint_atomic(paths, metadata)?;
        return Ok(None);
    }
    let json = encode_endpoint(paths, metadata)?;
    crate::fs_sec::write_private_file_atomic_with(&paths.endpoint_file, &json, |file| {
        publication::prepare(file, metadata)
    })
}

/// Resume publishes only a fresh, guarded file-backed generation. Revalidate
/// after sync and acquisition of the publication guard, immediately before rename.
pub fn publish_resume_endpoint(
    paths: &ResolvedPaths,
    metadata: &EndpointMetadata,
    check: impl FnOnce() -> bool,
) -> Result<fs::File, PlatformError> {
    if metadata.credential_backend != mnemosyne_protocol::CredentialBackendKind::ProtectedSecretFile
        || metadata.credential_revoked
        || metadata.credential_generation != 1
    {
        return Err(ownership_error());
    }
    let json = encode_endpoint(paths, metadata)?;
    crate::fs_sec::write_private_file_atomic_with(&paths.endpoint_file, &json, |file| {
        let guard = publication::prepare(file, metadata)?.ok_or_else(ownership_error)?;
        if !fs::symlink_metadata(&paths.endpoint_file)
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
            || !check()
        {
            return Err(ownership_error());
        }
        Ok(guard)
    })
}

fn encode_endpoint(
    paths: &ResolvedPaths,
    metadata: &EndpointMetadata,
) -> Result<Vec<u8>, PlatformError> {
    metadata.validate()?;
    if metadata.data_dir_id != paths.data_dir_id {
        return Err(ownership_error());
    }
    match read_endpoint_checked(paths) {
        Ok(previous) if previous.instance_id != metadata.instance_id => {
            return Err(ownership_error());
        }
        Ok(_) | Err(PlatformError::EndpointNotFound(_)) => {}
        Err(err) => return Err(err),
    }
    serde_json::to_vec_pretty(metadata).map_err(|e| PlatformError::Io {
        context: "serialize endpoint metadata".to_owned(),
        detail: e.to_string(),
    })
}

/// Verifies directory + file permissions/ACLs, reads `endpoint.json`, and validates protocol compatibility.
pub fn read_endpoint_checked(paths: &ResolvedPaths) -> Result<EndpointMetadata, PlatformError> {
    let bytes = read_endpoint_prefix(paths)?;
    if bytes.len() > MAX_ENDPOINT_FILE_BYTES {
        return Err(PlatformError::InvalidArgument(
            "endpoint metadata exceeds its size limit".to_owned(),
        ));
    }
    let meta: EndpointMetadata = match serde_json::from_slice(&bytes) {
        Ok(meta) => meta,
        Err(err) => {
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                check_recognizable_control_version(&value)?;
            }
            return Err(ProtocolError::InvalidMetadata(err.to_string()).into());
        }
    };
    meta.validate()?;
    if meta.data_dir_id != paths.data_dir_id {
        return Err(ownership_error());
    }
    Ok(meta)
}

fn read_endpoint_prefix(paths: &ResolvedPaths) -> Result<Vec<u8>, PlatformError> {
    if fs::symlink_metadata(&paths.endpoint_file)
        .is_err_and(|err| err.kind() == ErrorKind::NotFound)
    {
        return Err(PlatformError::EndpointNotFound(paths.endpoint_file.clone()));
    }
    read_private_file_prefix(&paths.endpoint_file, MAX_ENDPOINT_FILE_BYTES + 1)
}

/// Clears stale discovery under the matching data lock. Preserves unreadable
/// metadata under a quarantine name in the verified per-data runtime directory.
pub fn recover_endpoint_after_lock(
    paths: &ResolvedPaths,
    lock: &DataDirLock,
) -> Result<Option<Uuid>, PlatformError> {
    if lock.path() != paths.data_dir.join("daemon.lock")
        || paths.data_dir_id != compute_data_dir_id(&paths.data_dir)
        || paths.runtime_dir.file_name() != Some(OsStr::new(&paths.data_dir_id))
        || paths.endpoint_file != paths.runtime_dir.join("endpoint.json")
    {
        return Err(ownership_error());
    }

    let bytes = match read_endpoint_prefix(paths) {
        Ok(bytes) => bytes,
        Err(PlatformError::EndpointNotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    if bytes.len() <= MAX_ENDPOINT_FILE_BYTES
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
    {
        // Refuse an identified foreign owner or schema even if unrelated fields are damaged.
        if value
            .get("data_dir_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id != paths.data_dir_id)
        {
            return Err(ownership_error());
        }
        if let Some(schema_version) = value.get("schema_version").and_then(Value::as_u64)
            && schema_version != u64::from(ENDPOINT_SCHEMA_VERSION)
        {
            let found = u32::try_from(schema_version).map_err(|_| {
                ProtocolError::InvalidMetadata("unsupported endpoint schema".to_owned())
            })?;
            return Err(ProtocolError::IncompatibleEndpointSchema {
                found,
                expected: ENDPOINT_SCHEMA_VERSION,
            }
            .into());
        }
        check_recognizable_control_version(&value)?;
        if let Ok(meta) = serde_json::from_slice::<EndpointMetadata>(&bytes) {
            match meta.validate() {
                Ok(_) => {
                    remove_endpoint_file(paths)?;
                    return Ok(Some(meta.instance_id));
                }
                Err(
                    err @ (ProtocolError::IncompatibleEndpointSchema { .. }
                    | ProtocolError::IncompatibleMajorVersion { .. }),
                ) => return Err(err.into()),
                Err(_) => {}
            }
        }
    }

    let quarantine = paths
        .runtime_dir
        .join(format!("endpoint.corrupt-{}.json", Uuid::new_v4()));
    fs::rename(&paths.endpoint_file, quarantine).map_err(|err| PlatformError::Io {
        context: "quarantine damaged daemon endpoint".to_owned(),
        detail: err.to_string(),
    })?;
    Ok(None)
}

fn check_recognizable_control_version(value: &Value) -> Result<(), PlatformError> {
    if let Some(version) = value
        .get("control_protocol_version")
        .and_then(Value::as_str)
        && let Err(err @ ProtocolError::IncompatibleMajorVersion { .. }) =
            check_version_compatibility(version)
    {
        return Err(err.into());
    }
    Ok(())
}

/// Removes `endpoint.json` during graceful shutdown or after acquiring the exclusive `DataDirLock`.
///
/// Safety rule (ADR-002 §4.1): Callers MUST hold `DataDirLock` before invoking this function.
pub fn remove_endpoint_if_exists(
    paths: &ResolvedPaths,
    instance_id: Uuid,
) -> Result<(), PlatformError> {
    match read_endpoint_checked(paths) {
        Ok(metadata) if metadata.instance_id == instance_id => {}
        Ok(_) => return Err(ownership_error()),
        Err(PlatformError::EndpointNotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    }
    remove_endpoint_file(paths)
}

fn remove_endpoint_file(paths: &ResolvedPaths) -> Result<(), PlatformError> {
    fs::remove_file(&paths.endpoint_file).map_err(|e| PlatformError::Io {
        context: "remove daemon endpoint".to_owned(),
        detail: e.to_string(),
    })
}

/// Identifies the same foreign-owner error returned by discovery validation.
pub fn ownership_error() -> PlatformError {
    PlatformError::Protocol(ProtocolError::InvalidMetadata(
        "endpoint belongs to a different data directory or daemon instance".to_owned(),
    ))
}

pub fn write_shutdown_outcome(
    paths: &ResolvedPaths,
    outcome: &ShutdownOutcome,
) -> Result<(), PlatformError> {
    if outcome.data_dir_id != paths.data_dir_id {
        return Err(ownership_error());
    }
    let bytes = serde_json::to_vec(outcome).map_err(|err| PlatformError::Io {
        context: "serialize shutdown outcome".to_owned(),
        detail: err.to_string(),
    })?;
    write_private_file_atomic(&paths.runtime_dir.join("shutdown.json"), &bytes)
}

pub fn read_shutdown_outcome(
    paths: &ResolvedPaths,
    instance: Uuid,
) -> Result<ShutdownOutcome, PlatformError> {
    let bytes = read_private_file_checked(
        &paths.runtime_dir.join("shutdown.json"),
        MAX_ENDPOINT_FILE_BYTES,
    )?;
    let result: ShutdownOutcome =
        serde_json::from_slice(&bytes).map_err(|err| PlatformError::Io {
            context: "parse shutdown outcome".to_owned(),
            detail: err.to_string(),
        })?;
    if result.data_dir_id != paths.data_dir_id || result.instance_id != instance {
        return Err(ownership_error());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ensure_private_dir, resolve_and_prepare_paths};
    use mnemosyne_protocol::{
        CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
    };

    #[test]
    fn resume_and_publish_endpoint_atomic_hold_guard_for_file_and_os_keyring_but_not_env_or_revoked()
     {
        let dir = std::env::temp_dir().join(format!("mnem-endpoint-publish-{}", Uuid::new_v4()));
        ensure_private_dir(&dir).unwrap();
        let paths =
            resolve_and_prepare_paths(Some(&dir.join("data")), Some(&dir.join("runtime"))).unwrap();
        let instance = Uuid::new_v4();
        let make = |backend, generation, revoked| EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id: instance,
            data_dir_id: paths.data_dir_id.clone(),
            pid: std::process::id(),
            http_addr: "127.0.0.1:43111".parse().unwrap(),
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: 1,
            credential_backend: backend,
            credential_generation: generation,
            credential_revoked: revoked,
        };

        let resume = make(CredentialBackendKind::ProtectedSecretFile, 1, false);
        let staged = || {
            fs::read_dir(&paths.runtime_dir).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".endpoint.json.tmp-")
            })
        };
        for (ms, cancelled, bound) in [
            (15_000, false, true),
            (15_001, false, true),
            (14_999, true, true),
            (14_999, false, false),
        ] {
            let mut checked = false;
            assert!(
                publish_resume_endpoint(&paths, &resume, || {
                    assert!(staged());
                    checked = true;
                    ms < 15_000 && !cancelled && bound
                })
                .is_err()
            );
            assert!(checked && !staged() && !paths.endpoint_file.exists());
        }
        let guard = publish_resume_endpoint(&paths, &resume, || true).unwrap();
        assert!(publication_is_live(&paths, &resume));
        drop(guard);
        assert!(publish_resume_endpoint(&paths, &resume, || true).is_err());

        for (gen_no, backend) in [
            (1, CredentialBackendKind::ProtectedSecretFile),
            (2, CredentialBackendKind::OsKeyring),
        ] {
            let meta = make(backend, gen_no, false);
            let guard = publish_endpoint_atomic(&paths, &meta).unwrap();
            assert!(guard.is_some());
            assert!(publication_is_live(&paths, &meta));
            drop(guard);
            assert!(!publication_is_live(&paths, &meta));
        }

        let env_meta = make(CredentialBackendKind::EnvOverride, 3, false);
        assert!(
            publish_endpoint_atomic(&paths, &env_meta)
                .unwrap()
                .is_none()
        );
        assert!(!publication_is_live(&paths, &env_meta));

        let revoked_meta = make(CredentialBackendKind::OsKeyring, 4, true);
        assert!(
            publish_endpoint_atomic(&paths, &revoked_meta)
                .unwrap()
                .is_none()
        );
        assert!(!publication_is_live(&paths, &revoked_meta));

        let _ = fs::remove_dir_all(&dir);
    }
}
