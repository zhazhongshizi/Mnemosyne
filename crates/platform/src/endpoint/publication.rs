//! Additional local evidence for targeted CLI requests, never singleton authority.
//! Only the publishing daemon takes an exclusive lock. Observers try shared locks
//! so two concurrent observers cannot vouch for a stale publication.
use super::MAX_ENDPOINT_FILE_BYTES;
use crate::{ResolvedPaths, fs_sec::private_reader};
use mnemosyne_protocol::EndpointMetadata;
use std::{
    fs::File,
    io::{self, Read},
};

/// One observed publication, held open to prevent file ID reuse across samples.
pub struct PublicationPin(File, String, EndpointMetadata);
impl PublicationPin {
    pub fn capture(paths: &ResolvedPaths, expected: &EndpointMetadata) -> Option<Self> {
        let file = checked_file(paths, expected)?;
        let key =
            crate::fs_sec::daily::inspect_private_single_link_key(&paths.endpoint_file).ok()?;
        let pin = Self(file, key, expected.clone());
        pin.matches(paths, expected).then_some(pin)
    }
    pub fn matches(&self, paths: &ResolvedPaths, expected: &EndpointMetadata) -> bool {
        self.2 == *expected
            && crate::fs_sec::daily::verify_handle_matches_path_key(
                &self.0,
                &paths.endpoint_file,
                &self.1,
            )
            && matches!(try_region(&self.0, false), Ok(false))
            && publication_is_live(paths, expected)
            && crate::fs_sec::daily::verify_handle_matches_path_key(
                &self.0,
                &paths.endpoint_file,
                &self.1,
            )
    }
}

fn checked_file(paths: &ResolvedPaths, expected: &EndpointMetadata) -> Option<File> {
    checked_contents(private_reader(&paths.endpoint_file).ok()?, expected)
}

fn checked_contents(mut file: File, expected: &EndpointMetadata) -> Option<File> {
    let mut buf = Vec::new();
    (&mut file)
        .take(MAX_ENDPOINT_FILE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_ENDPOINT_FILE_BYTES
        && serde_json::from_slice::<EndpointMetadata>(&buf)
            .ok()
            .as_ref()
            == Some(expected))
    .then_some(file)
}

/// No observer can lock the new publication through endpoint.json yet.
/// Unsupported locking preserves legacy discovery, never targeted authority.
pub(super) fn prepare(
    file: File,
    expected: &EndpointMetadata,
) -> Result<Option<File>, crate::PlatformError> {
    let file = checked_contents(file, expected).ok_or_else(super::ownership_error)?;
    Ok(try_region(&file, true).unwrap_or(false).then_some(file))
}

/// Hold an already written fixture. Daemons use publish_endpoint_atomic instead.
/// Filesystems without this capability still support legacy commands.
pub fn hold_publication(paths: &ResolvedPaths, expected: &EndpointMetadata) -> Option<File> {
    let file = checked_file(paths, expected)?;
    try_region(&file, true).ok()?.then_some(file)
}

pub fn publication_is_live(paths: &ResolvedPaths, expected: &EndpointMetadata) -> bool {
    checked_file(paths, expected).is_some_and(|file| matches!(try_region(&file, false), Ok(false)))
}

#[cfg(unix)]
fn try_region(file: &File, exclusive: bool) -> io::Result<bool> {
    match if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    } {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(windows)]
fn try_region(file: &File, exclusive: bool) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::ERROR_LOCK_VIOLATION,
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0},
    };
    // Lock beyond the bounded discovery reads. Windows enforces byte locks
    // against ordinary I/O, including that of existing discovery clients.
    let mut at = OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: 65536,
                OffsetHigh: 0,
            },
        },
        ..Default::default()
    };
    let flags = LOCKFILE_FAIL_IMMEDIATELY
        | if exclusive {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            0
        };
    // SAFETY: private_reader owns a synchronous, non-overlapped file handle.
    // The offset lives through this immediate call. Closing the file releases the lock.
    if unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut at) } != 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ensure_private_dir, fs_sec::write_private_file_atomic_with, write_private_file_atomic,
    };

    #[test]
    fn guard_precedes_visibility_and_survives_replacement() {
        let dir = std::env::temp_dir().join(format!("mnem-publication-{}", uuid::Uuid::new_v4()));
        ensure_private_dir(&dir).unwrap();
        let path = dir.join("endpoint.json");
        write_private_file_atomic(&path, b"previous").unwrap();
        let old_reader = private_reader(&path).unwrap();
        assert!(try_region(&old_reader, false).unwrap());

        let guard = write_private_file_atomic_with(&path, b"next", |staged| {
            // The old reader still holds the original object. A competing read
            // cannot see the new publication until its exclusive lock is held.
            assert_eq!(std::fs::read(&path).unwrap(), b"previous");
            assert!(try_region(&staged, true).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), b"previous");
            Ok(staged)
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"next");
        let observer = private_reader(&path).unwrap();
        assert!(!try_region(&observer, false).unwrap());
        drop(guard);
        assert!(try_region(&observer, false).unwrap());
        drop(observer);
        drop(old_reader);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
