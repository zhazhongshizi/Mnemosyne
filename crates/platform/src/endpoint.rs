use std::{fs, io::ErrorKind};

use mnemosyne_protocol::{EndpointMetadata, ShutdownOutcome};
use uuid::Uuid;

use crate::{
    error::PlatformError,
    fs_sec::{read_private_file_checked, write_private_file_atomic},
    paths::ResolvedPaths,
};

const MAX_ENDPOINT_FILE_BYTES: usize = 8 * 1024;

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
    let json = serde_json::to_vec_pretty(metadata).map_err(|e| PlatformError::Io {
        context: "serialize endpoint metadata".to_owned(),
        detail: e.to_string(),
    })?;
    write_private_file_atomic(&paths.endpoint_file, &json)
}

/// Verifies directory + file permissions/ACLs, reads `endpoint.json`, and validates protocol compatibility.
pub fn read_endpoint_checked(paths: &ResolvedPaths) -> Result<EndpointMetadata, PlatformError> {
    if fs::symlink_metadata(&paths.endpoint_file)
        .is_err_and(|err| err.kind() == ErrorKind::NotFound)
    {
        return Err(PlatformError::EndpointNotFound(paths.endpoint_file.clone()));
    }
    let bytes = read_private_file_checked(&paths.endpoint_file, MAX_ENDPOINT_FILE_BYTES)?;
    let meta: EndpointMetadata = serde_json::from_slice(&bytes).map_err(|e| {
        PlatformError::Protocol(mnemosyne_protocol::ProtocolError::InvalidMetadata(
            e.to_string(),
        ))
    })?;
    meta.validate()?;
    if meta.data_dir_id != paths.data_dir_id {
        return Err(ownership_error());
    }
    Ok(meta)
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
    fs::remove_file(&paths.endpoint_file).map_err(|e| PlatformError::Io {
        context: "remove daemon endpoint".to_owned(),
        detail: e.to_string(),
    })
}

fn ownership_error() -> PlatformError {
    PlatformError::Protocol(mnemosyne_protocol::ProtocolError::InvalidMetadata(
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
