use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{Connection, params};
use sha2::Sha256;

use crate::StorageError;

pub(crate) fn fingerprint(
    conn: &Connection,
    project: &str,
    principal: &str,
    operation: &str,
    key: &str,
) -> Result<[u8; 32], StorageError> {
    let mac_key: [u8; 32] = conn
        .query_row(
            "SELECT value FROM memory_replay_mac_key WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key)
        .map_err(|_| StorageError::IntegrityFailure("invalid replay MAC key".to_owned()))?;
    mac.update(b"mnemosyne/erased-memory-replay/v1\0");
    for part in [project, principal, operation, key] {
        // All inputs are canonical UUIDs, fixed operation labels or validated ASCII keys.
        mac.update(part.as_bytes());
        mac.update(b"\0");
    }
    Ok(mac.finalize().into_bytes().into())
}

pub(crate) fn block_if_reserved(
    conn: &Connection,
    project: &str,
    principal: &str,
    operation: &str,
    key: &str,
    now: i64,
) -> Result<(), StorageError> {
    let key_mac = fingerprint(conn, project, principal, operation, key)?;
    let blocked: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_replay_blocks WHERE project_id = ?1 AND principal_id = ?2
               AND operation = ?3 AND key_mac = ?4 AND expires_at_ms > ?5)",
            params![project, principal, operation, key_mac.as_slice(), now],
            |r| r.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;
    if blocked {
        return Err(StorageError::Conflict(
            "idempotency key is temporarily reserved".to_owned(),
        ));
    }
    Ok(())
}
