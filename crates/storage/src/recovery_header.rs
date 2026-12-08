use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use crate::StorageError;

/// An intrinsic, durable discriminator written only by managed enrollment.
/// Managed and ordinary daemon backups must not be interchanged. Never use
/// this header as a proof that the contents or witness are valid.
pub(crate) const MANAGED_APPLICATION_ID: i32 = 0x4d4e5256; // MNRV
const SQLITE_SIGNATURE: &[u8] = b"SQLite format 3\0";
const APPLICATION_ID_OFFSET: usize = 68;

/// A small read of the installed main image, without opening SQLite, creating
/// journals, or relying on a user-supplied path prefix. Enrollment must commit
/// and sync its tag before WAL mode. Legacy clean or hot-WAL startups otherwise
/// keep their existing treatment. The managed path subsequently performs
/// strict descriptor, witness and read-only SQLite identity checks.
pub fn is_managed_recovery_database(path: &Path) -> Result<bool, StorageError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StorageError::Io(e.to_string())),
    };
    if !meta.is_file() {
        return Err(StorageError::InvalidArgument(
            "database header source must be a regular file entry".to_owned(),
        ));
    }
    let mut f = fs::File::open(path).map_err(|err| StorageError::Io(err.to_string()))?;
    if !f
        .metadata()
        .map_err(|err| StorageError::Io(err.to_string()))?
        .is_file()
    {
        return Err(StorageError::InvalidArgument(
            "database header source changed type".to_owned(),
        ));
    }
    let mut prefix = [0; APPLICATION_ID_OFFSET + 4];
    match f.read_exact(&mut prefix) {
        Ok(()) => Ok(prefix.starts_with(SQLITE_SIGNATURE)
            && prefix.ends_with(&MANAGED_APPLICATION_ID.to_be_bytes())),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(StorageError::Io(err.to_string())),
    }
}

/// Only the daemon's canonical image name is adjacent to the recovery
/// witness. Validation/benchmark databases don't acquire daemon authority
/// merely because they share a directory.
pub(crate) fn recovery_witness_for_daemon(path: &Path) -> Result<bool, StorageError> {
    if !path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|leaf| leaf.eq_ignore_ascii_case("mnemosyne.db"))
    {
        return Ok(false);
    }
    match fs::symlink_metadata(path.with_file_name(".offline-recovery-witness-v1")) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(StorageError::Io(err.to_string())),
    }
}
