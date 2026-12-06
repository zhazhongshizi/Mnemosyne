use std::{fs, path::Path};

use mnemosyne_protocol::EndpointMetadata;

use crate::{
    error::PlatformError,
    fs_sec::{ensure_private_dir, read_private_file_checked, write_private_file_atomic},
};

const MAX_ENDPOINT_FILE_BYTES: usize = 8 * 1024;

/// Atomically writes validated `EndpointMetadata` into `<runtime_dir>/endpoint.json`.
///
/// Enforces ADR-002 §3:
/// - Verifies `<runtime_dir>` has strict owner-only permissions/ACL.
/// - Validates schema version, protocol version, and `127.0.0.1` loopback address.
/// - Serializes structured metadata containing NO bearer token or secret material.
pub fn write_endpoint_atomic(
    endpoint_file: &Path,
    metadata: &EndpointMetadata,
) -> Result<(), PlatformError> {
    metadata.validate()?;
    if let Some(parent) = endpoint_file.parent() {
        ensure_private_dir(parent)?;
    }
    let json = serde_json::to_vec_pretty(metadata).map_err(|e| PlatformError::Io {
        context: "serialize endpoint metadata".to_owned(),
        detail: e.to_string(),
    })?;
    write_private_file_atomic(endpoint_file, &json)
}

/// Verifies directory + file permissions/ACLs, reads `endpoint.json`, and validates protocol compatibility.
pub fn read_endpoint_checked(endpoint_file: &Path) -> Result<EndpointMetadata, PlatformError> {
    if !endpoint_file.exists() {
        return Err(PlatformError::EndpointNotFound(endpoint_file.to_path_buf()));
    }
    let bytes = read_private_file_checked(endpoint_file, MAX_ENDPOINT_FILE_BYTES)?;
    let meta: EndpointMetadata = serde_json::from_slice(&bytes).map_err(|e| {
        PlatformError::Protocol(mnemosyne_protocol::ProtocolError::InvalidMetadata(
            e.to_string(),
        ))
    })?;
    meta.validate()?;
    Ok(meta)
}

/// Removes `endpoint.json` during graceful shutdown or after acquiring the exclusive `DataDirLock`.
///
/// Safety rule (ADR-002 §4.1): Callers MUST hold `DataDirLock` before invoking this function.
pub fn remove_endpoint_if_exists(endpoint_file: &Path) -> Result<(), PlatformError> {
    if endpoint_file.exists() {
        fs::remove_file(endpoint_file).map_err(|e| PlatformError::Io {
            context: format!("remove endpoint file {}", endpoint_file.display()),
            detail: e.to_string(),
        })?;
    }
    Ok(())
}
