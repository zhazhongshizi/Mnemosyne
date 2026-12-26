//! Private single-profile store. No discovery, recursive creation or in-place repair.
use super::*;
use crate::workspace::{managed_key, validate_local_path};
use sha2::{Digest, Sha256};
use std::{env, io::ErrorKind, path::PathBuf, time::Instant};

/// Keep the previous private object until the replacement is synced. In
/// particular, do not prepare or recreate a missing runtime directory.
pub fn rotate_resume_admin(
    paths: &crate::ResolvedPaths,
    old_key: &str,
    check: impl Fn() -> bool,
) -> std::result::Result<crate::SecretToken, PlatformError> {
    let invalid = || PlatformError::InvalidArgument("resume credential changed".into());
    let token = crate::SecretToken::generate()?;
    let path = &paths.secret_file;
    if !check() {
        return Err(invalid());
    }
    write_private_file_atomic_with(path, token.as_hex_str().as_bytes(), |_| {
        if inspect_private_single_link_key(path).as_deref() != Ok(old_key) || !check() {
            return Err(invalid());
        }
        Ok(())
    })?;
    Ok(token)
}
const PENDING: &str = "resume-pending-v1.json";
const DELIVERY_PENDING: &str = "delivery-pending-v1.json";
pub const CHANGE_LIMIT: usize = 16 * 1024;
const REISSUE_PENDING: &str = "reissue-pending-v1.json";
const NAME: &str = "target-v1.json";
const HANDOFF_NAME: &str = "parked-v1.json";
const UPGRADE_HANDOFF_NAME: &str = "parked-upgrade-v1.json";
const LIMIT: usize = 65536;
pub const HANDOFF_LIMIT: usize = 4096;
pub const REISSUE_PENDING_LIMIT: usize = 8192;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Conflict,
    Timeout,
    PublishUnknown,
}
use Failure::*;
type Result<T> = std::result::Result<T, Failure>;

fn base() -> Result<PathBuf> {
    let var = |key: &str| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    #[cfg(windows)]
    let u = var("LOCALAPPDATA").ok_or(Invalid)?;
    #[cfg(target_os = "macos")]
    let u = var("HOME")
        .ok_or(Invalid)?
        .join("Library")
        .join("Application Support");
    #[cfg(all(unix, not(target_os = "macos")))]
    let u = match var("XDG_DATA_HOME") {
        Some(p) => p,
        None => var("HOME").ok_or(Invalid)?.join(".local").join("share"),
    };
    Ok(u)
}

fn missing(p: &Path) -> Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(m) if !m.is_symlink() && !is_reparse_point(&m) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        _ => Err(Invalid),
    }
}

fn key(path: &Path, dir: bool) -> Result<String> {
    managed_key(path, dir).map_err(|_| Invalid)
}

#[cfg(windows)]
fn trusted_base(u: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    let mut root: Vec<u16> = u
        .ancestors()
        .last()
        .ok_or(Invalid)?
        .as_os_str()
        .encode_wide()
        .collect();
    root.push(0);
    let mut format = [0u16; 32];
    // SAFETY: root is NUL terminated, format is writable for the supplied length.
    let ok = unsafe {
        GetDriveTypeW(root.as_ptr()) == 3
            && GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                format.as_mut_ptr(),
                format.len() as u32,
            ) != 0
    };
    if !ok
        || !format
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .eq("NTFS".encode_utf16())
    {
        return Err(Invalid);
    }
    for path in u.ancestors() {
        let file = open_no_follow(path, true, false, false).map_err(|_| Invalid)?;
        win_acl::inspect_acl(&file, path, false, Some(path == u)).map_err(|_| Invalid)?;
    }
    Ok(())
}

#[cfg(unix)]
fn trusted_base(u: &Path) -> Result<()> {
    use std::os::unix::{fs::MetadataExt, io::AsRawFd};
    let file = open_no_follow(u, true, false, false).map_err(|_| Invalid)?;
    let m = file.metadata().map_err(|_| Invalid)?;
    // SAFETY: geteuid has no preconditions, file remains open and statfs is an output buffer.
    let (uid, info) = unsafe {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) != 0 {
            return Err(Invalid);
        }
        (libc::geteuid(), info.assume_init())
    };
    #[cfg(target_os = "linux")]
    let supported = matches!(
        info.f_type as u64,
        0xef53 | 0x58465342 | 0x9123683e | 0x01021994 | 0x794c7630
    );
    #[cfg(target_os = "macos")]
    let supported = info.f_flags & libc::MNT_LOCAL as u32 != 0;
    if !supported || m.uid() != uid || m.mode() & 0o022 != 0 {
        return Err(Invalid);
    }
    Ok(())
}

fn inspect_base(raw: &Path) -> Result<(PathBuf, String)> {
    validate_local_path(raw).map_err(|_| Invalid)?;
    let id = key(raw, true)?;
    let u = fs::canonicalize(raw).map_err(|_| Invalid)?;
    validate_local_path(&u).map_err(|_| Invalid)?;
    trusted_base(&u)?;
    if key(&u, true)? != id {
        return Err(Invalid);
    }
    for ancestor in u.ancestors() {
        if !missing(&ancestor.join(".git"))? {
            return Err(Invalid);
        }
    }
    Ok((u, id))
}

fn exact_mode(file: &fs::File, dir: bool) -> Result<()> {
    let m = file.metadata().map_err(|_| Invalid)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.mode() & 0o7777 != if dir { 0o700 } else { 0o600 } {
            return Err(Invalid);
        }
    }
    #[cfg(windows)]
    if !dir && m.permissions().readonly() {
        return Err(Invalid);
    }
    Ok(())
}

// Match the PAL key on the very handle whose ACL, link count and bytes
// we inspect. A name-only check would not bind the read to that object.
#[cfg(windows)]
fn handle_key(file: &fs::File) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: file owns a live handle and info is a correctly sized output buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(Invalid);
    }
    Ok(format!(
        "{:x}:{:032x}",
        info.VolumeSerialNumber,
        u128::from_le_bytes(info.FileId.Identifier)
    ))
}
#[cfg(unix)]
fn handle_key(file: &fs::File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(|_| Invalid)?;
    Ok(format!("{:x}:{:x}", m.dev(), m.ino()))
}

fn directory(p: &Path) -> Result<String> {
    let id = key(p, true)?;
    let file = open_no_follow(p, true, false, false).map_err(|_| Invalid)?;
    verify_open_object(p, &file, true, true).map_err(|_| Invalid)?;
    exact_mode(&file, true)?;
    #[cfg(unix)]
    trusted_base(p)?;
    if handle_key(&file)? != id || !missing(&p.join(".git"))? || key(p, true)? != id {
        return Err(Invalid);
    }
    Ok(id)
}

#[derive(PartialEq, Eq)]
struct Record {
    id: String,
    bytes: Vec<u8>,
}
fn read(p: &Path) -> Result<Record> {
    read_limited(p, LIMIT)
}

fn read_limited(p: &Path, limit: usize) -> Result<Record> {
    let id = key(p, false)?;
    let file = open_no_follow(p, false, false, false).map_err(|_| Invalid)?;
    verify_open_object(p, &file, false, true).map_err(|_| Invalid)?;
    verify_single_link(&file, p).map_err(|_| Invalid)?;
    exact_mode(&file, false)?;
    if handle_key(&file)? != id {
        return Err(Invalid);
    }
    let bytes = read_bounded_handle(file, p, limit).map_err(|_| Invalid)?;
    if key(p, false)? != id {
        return Err(Invalid);
    }
    Ok(Record { id, bytes })
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(windows)]
fn open_metadata_only_no_follow(path: &Path) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, READ_CONTROL,
    };
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || is_reparse_point(&meta))
    {
        return Err(Invalid);
    }
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| Invalid)
}

/// Validates an already-existing regular private single-link database file without opening SQLite
/// or opening the file for data reads, returning its PAL object key.
///
/// On Windows, SQLite inherits the private data directory's user-only DACL (without the protected
/// bit on the child file itself). On Unix, SQLite creates files inside the `0700` private directory
/// respecting process umask (`0644` or `0600`), so we enforce current-user ownership, single link,
/// non-symlink regular file, no group/world write bits, and minimum SQLite header length (100 B).
pub fn inspect_existing_database_key(data_dir: &Path, db_path: &Path) -> Result<String> {
    verify_private_dir(data_dir).map_err(|_| Invalid)?;
    if db_path.parent() != Some(data_dir) {
        return Err(Invalid);
    }
    inspect_sqlite_file_key(db_path, true)
}

/// Read exactly the SQLite header on a single handle pinned to an existing private database.
/// No SQLite open or side effects. Callers hold the existing daemon lock independently.
pub fn read_existing_database_header(
    data_dir: &Path,
    path: &Path,
    expected: &str,
) -> Result<[u8; 100]> {
    if inspect_existing_database_key(data_dir, path)? != expected {
        return Err(Invalid);
    }
    let mut file = open_no_follow(path, false, false, false).map_err(|_| Invalid)?;
    if handle_key(&file)? != expected {
        return Err(Invalid);
    }
    verify_single_link(&file, path).map_err(|_| Invalid)?;
    let mut header = [0u8; 100];
    file.read_exact(&mut header).map_err(|_| Invalid)?;
    if inspect_existing_database_key(data_dir, path)? != expected {
        return Err(Invalid);
    }
    Ok(header)
}

/// Validates an optional running SQLite sidecar (`-wal` / `-shm`) without reading its contents.
pub fn verify_existing_sqlite_sidecar(data_dir: &Path, sidecar_path: &Path) -> Result<()> {
    verify_private_dir(data_dir).map_err(|_| Invalid)?;
    if sidecar_path.parent() != Some(data_dir) {
        return Err(Invalid);
    }
    inspect_sqlite_file_key(sidecar_path, false).map(|_| ())
}

fn inspect_sqlite_file_key(path: &Path, require_db_len: bool) -> Result<String> {
    let id = key(path, false)?;
    #[cfg(windows)]
    {
        let file = open_metadata_only_no_follow(path)?;
        let meta = file.metadata().map_err(|_| Invalid)?;
        if meta.file_type().is_symlink() || is_reparse_point(&meta) || !meta.is_file() {
            return Err(Invalid);
        }
        if require_db_len && meta.len() < 100 {
            return Err(Invalid);
        }
        verify_single_link(&file, path).map_err(|_| Invalid)?;
        verify_open_object(path, &file, false, false).map_err(|_| Invalid)?;
        if handle_key(&file)? != id || key(path, false)? != id {
            return Err(Invalid);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        validate_ancestors(path).map_err(|_| Invalid)?;
        let meta = fs::symlink_metadata(path).map_err(|_| Invalid)?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
            return Err(Invalid);
        }
        if require_db_len && meta.len() < 100 {
            return Err(Invalid);
        }
        // SAFETY: `libc::geteuid()` has no pointer arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        if meta.uid() != uid || (meta.mode() & 0o022) != 0 {
            return Err(Invalid);
        }
        let actual = format!("{:x}:{:x}", meta.dev(), meta.ino());
        if actual != id || key(path, false)? != id {
            return Err(Invalid);
        }
    }
    Ok(id)
}

/// Verifies an existing private single-link regular file inside a private parent directory
/// without opening the file for data reads (e.g. `auth.token` presence/identity/ACL check)
/// and returns its PAL object key.
pub fn inspect_private_single_link_key(path: &Path) -> Result<String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(Invalid)?;
    verify_private_dir(parent).map_err(|_| Invalid)?;
    let id = key(path, false)?;
    #[cfg(windows)]
    {
        // Opens with `FILE_READ_ATTRIBUTES | READ_CONTROL` only (no `FILE_READ_DATA`).
        let file = open_metadata_only_no_follow(path)?;
        verify_open_object(path, &file, false, true).map_err(|_| Invalid)?;
        verify_single_link(&file, path).map_err(|_| Invalid)?;
        if handle_key(&file)? != id || key(path, false)? != id {
            return Err(Invalid);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Inspect via `lstat(2)` without calling `open(2)` on the secret file.
        validate_ancestors(path).map_err(|_| Invalid)?;
        let meta = fs::symlink_metadata(path).map_err(|_| Invalid)?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
            return Err(Invalid);
        }
        // SAFETY: `libc::geteuid()` has no pointer arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        if meta.uid() != uid || (meta.mode() & 0o077) != 0 {
            return Err(Invalid);
        }
        let actual = format!("{:x}:{:x}", meta.dev(), meta.ino());
        if actual != id || key(path, false)? != id {
            return Err(Invalid);
        }
    }
    Ok(id)
}

/// Reads an existing private single-link regular file inside a private parent directory on one
/// opened handle, returning `(object_key, raw_bytes, sha256_lower_hex)`.
pub fn read_private_single_link_with_identity(
    path: &Path,
    max_bytes: usize,
) -> Result<(String, Vec<u8>, String)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(Invalid)?;
    verify_private_dir(parent).map_err(|_| Invalid)?;
    let id = key(path, false)?;
    let file = open_no_follow(path, false, false, false).map_err(|_| Invalid)?;
    verify_open_object(path, &file, false, true).map_err(|_| Invalid)?;
    verify_single_link(&file, path).map_err(|_| Invalid)?;
    if handle_key(&file)? != id {
        return Err(Invalid);
    }
    let bytes = read_bounded_handle(file, path, max_bytes).map_err(|_| Invalid)?;
    if key(path, false)? != id {
        return Err(Invalid);
    }
    let digest = sha256_lower_hex(&bytes);
    Ok((id, bytes, digest))
}

/// Opens an existing empty private single-link `workspace-config.lock` read-only (never creating)
/// and returns `(file, object_key)` bound to the same OS handle.
pub fn open_existing_config_lock_with_key(data_dir: &Path) -> Result<(fs::File, String)> {
    let path = data_dir.join("workspace-config.lock");
    let id = key(&path, false)?;
    let file = open_existing_configuration_lock(data_dir).map_err(|_| Invalid)?;
    if handle_key(&file)? != id || key(&path, false)? != id {
        return Err(Invalid);
    }
    Ok((file, id))
}

/// Opens an already-existing lock file read-only (`create=false, write=false`), verifying private
/// parent directory, non-symlink regular file, user-only ACL/mode, single link, and exact handle key.
pub(crate) fn open_existing_readonly_lock_handle(
    lock_path: &Path,
    expected_key: &str,
) -> std::result::Result<fs::File, ExistingLockOpenError> {
    let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(ExistingLockOpenError::Unsafe);
    };
    if verify_private_dir(parent).is_err() {
        return Err(ExistingLockOpenError::Unsafe);
    }
    match fs::symlink_metadata(lock_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(ExistingLockOpenError::Missing),
        Err(_) => return Err(ExistingLockOpenError::Unsafe),
        Ok(m) if m.file_type().is_symlink() || is_reparse_point(&m) || !m.is_file() => {
            return Err(ExistingLockOpenError::Unsafe);
        }
        Ok(_) => {}
    }
    let Ok(before) = key(lock_path, false) else {
        return Err(ExistingLockOpenError::Unsafe);
    };
    if before != expected_key {
        return Err(ExistingLockOpenError::KeyMismatch);
    }
    let Ok(file) = open_no_follow(lock_path, false, false, false) else {
        return Err(ExistingLockOpenError::Unsafe);
    };
    if verify_open_object(lock_path, &file, false, false).is_err()
        || verify_single_link(&file, lock_path).is_err()
    {
        return Err(ExistingLockOpenError::Unsafe);
    }
    let Ok(actual) = handle_key(&file) else {
        return Err(ExistingLockOpenError::Unsafe);
    };
    if actual != expected_key {
        return Err(ExistingLockOpenError::KeyMismatch);
    }
    if key(lock_path, false).ok().as_deref() != Some(expected_key) {
        return Err(ExistingLockOpenError::KeyMismatch);
    }
    Ok(file)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExistingLockOpenError {
    Missing,
    KeyMismatch,
    Unsafe,
}

pub(crate) fn verify_handle_matches_path_key(
    file: &fs::File,
    path: &Path,
    expected_key: &str,
) -> bool {
    handle_key(file).ok().as_deref() == Some(expected_key)
        && key(path, false).ok().as_deref() == Some(expected_key)
}

pub struct Store {
    raw: PathBuf,
    u: PathBuf,
    base_key: String,
    dir: PathBuf,
    dir_key: Option<String>,
    record: Option<Record>,
    handoff: Option<Record>,
    upgrade_handoff: Option<Record>,
    pending: Option<Record>,
    reissue_pending: Option<Record>,
    delivery_pending: Option<Record>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffPresence {
    Absent,
    Present,
}

impl Store {
    pub fn open() -> Result<Self> {
        Self::at(base()?)
    }
    fn at(raw: PathBuf) -> Result<Self> {
        let (u, base_key) = inspect_base(&raw)?;
        let dir = u.join("mnemosyne-daily");
        let mut s = Self {
            raw,
            u,
            base_key,
            dir,
            dir_key: None,
            record: None,
            handoff: None,
            upgrade_handoff: None,
            pending: None,
            reissue_pending: None,
            delivery_pending: None,
        };
        if !missing(&s.dir)? {
            s.dir_key = Some(directory(&s.dir)?);
            let path = s.dir.join(NAME);
            if !missing(&path)? {
                s.record = Some(read(&path)?);
            }
        }
        s.verify()?;
        Ok(s)
    }

    pub fn load_daily_state(&mut self) -> Result<()> {
        self.verify()?;
        if self.dir_key.is_none() {
            return Ok(());
        }
        for (name, limit, slot) in [
            (HANDOFF_NAME, HANDOFF_LIMIT, &mut self.handoff),
            (
                UPGRADE_HANDOFF_NAME,
                HANDOFF_LIMIT,
                &mut self.upgrade_handoff,
            ),
            (PENDING, HANDOFF_LIMIT, &mut self.pending),
            (REISSUE_PENDING, CHANGE_LIMIT, &mut self.reissue_pending),
            (DELIVERY_PENDING, CHANGE_LIMIT, &mut self.delivery_pending),
        ] {
            let path = self.dir.join(name);
            *slot = if missing(&path)? {
                None
            } else {
                Some(read_limited(&path, limit)?)
            };
        }
        self.verify_daily_state()?;
        Ok(())
    }

    pub fn has_conflicting_state(&self) -> bool {
        (self.pending.is_some() && self.reissue_pending.is_some())
            || (self.delivery_pending.is_some()
                && (self.pending.is_some()
                    || self.reissue_pending.is_some()
                    || self.handoff.is_some()
                    || self.upgrade_handoff.is_some()))
            || (self.handoff.is_some() && self.upgrade_handoff.is_some())
    }

    pub fn reissue_pending(&self) -> Option<(&str, &[u8])> {
        self.reissue_pending
            .as_ref()
            .map(|r| (r.id.as_str(), r.bytes.as_slice()))
    }

    pub fn upgrade_handoff_bytes(&self) -> Option<&[u8]> {
        self.upgrade_handoff.as_ref().map(|r| r.bytes.as_slice())
    }

    pub fn upgrade_handoff_key(&self) -> Option<&str> {
        self.upgrade_handoff.as_ref().map(|r| r.id.as_str())
    }

    pub fn verify_daily_state(&self) -> Result<()> {
        self.audit_daily_state(None)
    }

    fn audit_daily_state(&self, temp: Option<&Path>) -> Result<()> {
        self.verify()?;
        if self.dir_key.is_none() {
            return Ok(());
        }
        if self.record.is_none()
            && (self.handoff.is_some()
                || self.upgrade_handoff.is_some()
                || self.pending.is_some()
                || self.reissue_pending.is_some()
                || self.delivery_pending.is_some())
        {
            return Err(Invalid);
        }
        for item in fs::read_dir(&self.dir).map_err(|_| Invalid)? {
            let path = item.map_err(|_| Invalid)?.path();
            if Some(path.as_path()) != temp
                && ![
                    NAME,
                    HANDOFF_NAME,
                    UPGRADE_HANDOFF_NAME,
                    PENDING,
                    REISSUE_PENDING,
                    DELIVERY_PENDING,
                ]
                .iter()
                .any(|n| self.dir.join(n) == path)
            {
                return Err(Invalid);
            }
        }
        for (name, limit, r) in [
            (HANDOFF_NAME, HANDOFF_LIMIT, &self.handoff),
            (UPGRADE_HANDOFF_NAME, HANDOFF_LIMIT, &self.upgrade_handoff),
            (PENDING, HANDOFF_LIMIT, &self.pending),
            (REISSUE_PENDING, CHANGE_LIMIT, &self.reissue_pending),
            (DELIVERY_PENDING, CHANGE_LIMIT, &self.delivery_pending),
        ] {
            let path = self.dir.join(name);
            match r {
                Some(expected) if read_limited(&path, limit)? == *expected => {}
                None if missing(&path)? => {}
                _ => return Err(Invalid),
            }
        }
        Ok(())
    }

    /// Publishes `reissue-pending-v1.json` without overwriting, mutually exclusive with `resume-pending-v1.json`.
    pub fn commit_reissue_pending(
        &mut self,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        if bytes.len() > REISSUE_PENDING_LIMIT {
            return Err(Invalid);
        }
        self.save_change(true, false, bytes, check)
    }

    pub fn delivery_pending(&self) -> Option<(&str, &[u8])> {
        self.delivery_pending
            .as_ref()
            .map(|r| (r.id.as_str(), r.bytes.as_slice()))
    }

    /// Creation is no-clobber. Advance only the exact record loaded under the configuration lock.
    pub fn save_change(
        &mut self,
        reissue: bool,
        replace: bool,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        let name = if reissue {
            REISSUE_PENDING
        } else {
            DELIVERY_PENDING
        };
        let existing = if reissue {
            &self.reissue_pending
        } else {
            &self.delivery_pending
        };
        if existing.is_some() != replace
            || (reissue && self.delivery_pending.is_some())
            || (!reissue
                && (self.reissue_pending.is_some()
                    || self.handoff.is_some()
                    || self.upgrade_handoff.is_some()))
        {
            return Err(Invalid);
        }
        self.publish_change(name, CHANGE_LIMIT, replace, bytes, check)
    }

    pub fn update_delivery_profile(
        &mut self,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        if self.delivery_pending.is_none() {
            return Err(Invalid);
        }
        self.publish_change(NAME, LIMIT, true, bytes, check)
    }

    /// The child seals the admissible subset while the old daemon lock and
    /// configuration lock are still held, before promotion can take place.
    pub fn select_resume_members(
        &mut self,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        if self.pending.is_none() || self.handoff.is_none() {
            return Err(Invalid);
        }
        self.publish_change(PENDING, HANDOFF_LIMIT, true, bytes, check)
    }

    fn publish_change(
        &mut self,
        name: &str,
        limit: usize,
        replace: bool,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        self.verify_daily_state()?;
        if self.record.is_none()
            || (self.pending.is_some() && name != PENDING)
            || self.has_conflicting_state()
            || bytes.is_empty()
            || bytes.len() > limit
            || !check()
        {
            return Err(Invalid);
        }
        let dest = self.dir.join(name);
        let tmp = self.dir.join(format!(".reissue-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| PublishUnknown)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| PublishUnknown)?;
        let id = handle_key(&file).map_err(|_| PublishUnknown)?;
        if key(&tmp, false).as_ref() != Ok(&id) {
            return Err(PublishUnknown);
        }
        let written = check()
            && file.write_all(&bytes).is_ok()
            && check()
            && file.sync_all().is_ok()
            && check();
        drop(file);
        let pending = Record { id, bytes };
        if !written
            || self.audit_daily_state(Some(&tmp)).is_err()
            || read_limited(&tmp, limit).as_ref() != Ok(&pending)
            || !check()
        {
            if self.audit_daily_state(Some(&tmp)).is_ok()
                && inspect_private_single_link_key(&tmp).as_ref() == Ok(&pending.id)
                && fs::remove_file(&tmp).is_ok()
                && self.verify_daily_state().is_ok()
            {
                return Err(Invalid);
            }
            return Err(PublishUnknown);
        }
        if replace {
            fs::rename(&tmp, &dest).map_err(|_| PublishUnknown)?;
        } else {
            fs::hard_link(&tmp, &dest).map_err(|_| PublishUnknown)?;
            if key(&tmp, false).as_ref() != Ok(&pending.id)
                || key(&dest, false).as_ref() != Ok(&pending.id)
                || !check()
            {
                return Err(PublishUnknown);
            }
            fs::remove_file(tmp).map_err(|_| PublishUnknown)?;
        }
        match name {
            NAME => self.record = Some(pending),
            PENDING => self.pending = Some(pending),
            REISSUE_PENDING => self.reissue_pending = Some(pending),
            _ => self.delivery_pending = Some(pending),
        }
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    pub fn clear_reissue_pending(&mut self, check: impl FnOnce() -> bool) -> Result<()> {
        self.clear_change(true, check)
    }

    pub fn clear_change(&mut self, reissue: bool, check: impl FnOnce() -> bool) -> Result<()> {
        self.verify_daily_state()?;
        if self.has_conflicting_state() {
            return Err(Invalid);
        }
        let (name, slot) = if reissue {
            (REISSUE_PENDING, &mut self.reissue_pending)
        } else {
            (DELIVERY_PENDING, &mut self.delivery_pending)
        };
        if slot.is_none() || !check() {
            return Err(Invalid);
        }
        fs::remove_file(self.dir.join(name)).map_err(|_| PublishUnknown)?;
        *slot = None;
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    /// Conditionally replaces `parked-v1.json` (or `parked-upgrade-v1.json` when `upgrade == true`)
    /// with updated delivery digest during offline reissue completion.
    pub fn replace_handoff_bytes(
        &mut self,
        upgrade: bool,
        bytes: Vec<u8>,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        self.verify_daily_state()?;
        let has_target = if upgrade {
            self.upgrade_handoff.is_some()
        } else {
            self.handoff.is_some()
        };
        if !has_target
            || self.reissue_pending.is_none()
            || self.has_conflicting_state()
            || bytes.is_empty()
            || bytes.len() > HANDOFF_LIMIT
            || !check()
        {
            return Err(Invalid);
        }
        let dest = self.dir.join(if upgrade {
            UPGRADE_HANDOFF_NAME
        } else {
            HANDOFF_NAME
        });
        let tmp = self.dir.join(format!(".handoff-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| PublishUnknown)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| PublishUnknown)?;
        let id = handle_key(&file).map_err(|_| PublishUnknown)?;
        if key(&tmp, false).as_ref() != Ok(&id) {
            return Err(PublishUnknown);
        }
        let written = check()
            && file.write_all(&bytes).is_ok()
            && check()
            && file.sync_all().is_ok()
            && check();
        drop(file);
        let updated = Record { id, bytes };
        if !written
            || self.audit_daily_state(Some(&tmp)).is_err()
            || read_limited(&tmp, HANDOFF_LIMIT).as_ref() != Ok(&updated)
            || !check()
        {
            if self.audit_daily_state(Some(&tmp)).is_ok()
                && inspect_private_single_link_key(&tmp).as_ref() == Ok(&updated.id)
                && fs::remove_file(&tmp).is_ok()
                && self.verify_daily_state().is_ok()
            {
                return Err(Invalid);
            }
            return Err(PublishUnknown);
        }
        fs::rename(&tmp, &dest).map_err(|_| PublishUnknown)?;
        if upgrade {
            self.upgrade_handoff = Some(updated);
        } else {
            self.handoff = Some(updated);
        }
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    /// Publishes `parked-upgrade-v1.json` without overwriting, mutually exclusive with `parked-v1.json`.
    pub fn publish_upgrade_handoff(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        mut check: impl FnMut(&Self) -> bool,
    ) -> Result<()> {
        if self.record.is_none()
            || self.dir_key.is_none()
            || self.handoff.is_some()
            || self.upgrade_handoff.is_some()
            || self.pending.is_some()
            || self.reissue_pending.is_some()
            || bytes.is_empty()
            || bytes.len() > HANDOFF_LIMIT
        {
            return Err(Invalid);
        }
        if self.inspect_strict_dir_entries()? == HandoffPresence::Present {
            return Err(Conflict);
        }
        let dest = self.dir.join(UPGRADE_HANDOFF_NAME);
        let tmp_name_str = format!(".parked-upgrade-{}.tmp", Uuid::new_v4());
        let tmp = self.dir.join(&tmp_name_str);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| Invalid)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| Invalid)?;
        let id = handle_key(&file)?;
        if key(&tmp, false)? != id {
            return Err(Invalid);
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Invalid)?;
        drop(file);
        let pending = Record { id, bytes };
        let result = (|| {
            if !check(self) {
                return Err(Invalid);
            }
            self.audit_daily_state(Some(&tmp))?;
            if read_limited(&tmp, HANDOFF_LIMIT)? != pending {
                return Err(Invalid);
            }
            if !missing(&dest)? {
                return Err(Conflict);
            }
            if Instant::now() >= deadline {
                return Err(Timeout);
            }
            match fs::hard_link(&tmp, &dest) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Conflict),
                Err(_) => Err(PublishUnknown),
            }
        })();
        if let Err(e) = result {
            if e != PublishUnknown
                && self.verify_dirs().is_ok()
                && read_limited(&tmp, HANDOFF_LIMIT).is_ok_and(|r| r == pending)
            {
                let _ = fs::remove_file(&tmp);
            }
            return Err(e);
        }
        if self.verify().is_err()
            || key(&tmp, false).as_ref() != Ok(&pending.id)
            || key(&dest, false).as_ref() != Ok(&pending.id)
            || fs::remove_file(&tmp).is_err()
        {
            return Err(PublishUnknown);
        }
        self.upgrade_handoff = Some(pending);
        if !check(self) || self.verify_daily_state().is_err() || Instant::now() >= deadline {
            return Err(PublishUnknown);
        }
        Ok(())
    }

    /// Commits a resume pending record or target switch when working from `parked-upgrade-v1.json`.
    pub fn commit_upgrade_resume(
        &mut self,
        bytes: Vec<u8>,
        switch: bool,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        self.verify_daily_state()?;
        if self.upgrade_handoff.is_none()
            || self.delivery_pending.is_some()
            || self.handoff.is_some()
            || self.reissue_pending.is_some()
            || self.pending.is_some() != switch
            || bytes.is_empty()
            || bytes.len() > if switch { LIMIT } else { HANDOFF_LIMIT }
            || !check()
        {
            return Err(Invalid);
        }
        let dest = self.dir.join(if switch { NAME } else { PENDING });
        let tmp = self.dir.join(format!(".resume-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| PublishUnknown)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| PublishUnknown)?;
        let id = handle_key(&file).map_err(|_| PublishUnknown)?;
        if key(&tmp, false).as_ref() != Ok(&id) {
            return Err(PublishUnknown);
        }
        let written = check()
            && file.write_all(&bytes).is_ok()
            && check()
            && file.sync_all().is_ok()
            && check();
        drop(file);
        let pending = Record { id, bytes };
        if !written
            || self.audit_daily_state(Some(&tmp)).is_err()
            || read(&tmp).as_ref() != Ok(&pending)
            || !check()
        {
            if self.audit_daily_state(Some(&tmp)).is_ok()
                && inspect_private_single_link_key(&tmp).as_ref() == Ok(&pending.id)
                && fs::remove_file(&tmp).is_ok()
                && self.verify_daily_state().is_ok()
            {
                return Err(Invalid);
            }
            return Err(PublishUnknown);
        }
        if switch {
            fs::rename(&tmp, &dest).map_err(|_| PublishUnknown)?;
            self.record = Some(pending);
        } else {
            fs::hard_link(&tmp, &dest).map_err(|_| PublishUnknown)?;
            if key(&tmp, false).as_ref() != Ok(&pending.id)
                || key(&dest, false).as_ref() != Ok(&pending.id)
                || !check()
            {
                return Err(PublishUnknown);
            }
            fs::remove_file(tmp).map_err(|_| PublishUnknown)?;
            self.pending = Some(pending);
        }
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    pub fn finish_upgrade_resume_step(&mut self, check: impl FnOnce() -> bool) -> Result<()> {
        self.verify_daily_state()?;
        if self.pending.is_none()
            || self.reissue_pending.is_some()
            || self.delivery_pending.is_some()
            || !check()
        {
            return Err(Invalid);
        }
        let (name, slot) = if self.upgrade_handoff.is_some() {
            (UPGRADE_HANDOFF_NAME, &mut self.upgrade_handoff)
        } else if self.handoff.is_some() {
            (HANDOFF_NAME, &mut self.handoff)
        } else {
            (PENDING, &mut self.pending)
        };
        fs::remove_file(self.dir.join(name)).map_err(|_| PublishUnknown)?;
        *slot = None;
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    pub fn discard_unpromoted_any(&mut self, check: impl FnOnce() -> bool) -> Result<()> {
        self.verify_daily_state()?;
        if (self.handoff.is_none() && self.upgrade_handoff.is_none())
            || self.pending.is_none()
            || self.reissue_pending.is_some()
            || self.delivery_pending.is_some()
            || !check()
        {
            return Err(Invalid);
        }
        fs::remove_file(self.dir.join(PENDING)).map_err(|_| PublishUnknown)?;
        self.pending = None;
        self.verify_daily_state().map_err(|_| PublishUnknown)
    }

    pub fn load_resume(&mut self) -> Result<bool> {
        self.verify()?;
        if self.dir_key.is_none() {
            return Ok(false);
        }
        for (name, slot) in [
            (HANDOFF_NAME, &mut self.handoff),
            (PENDING, &mut self.pending),
        ] {
            let path = self.dir.join(name);
            *slot = if missing(&path)? {
                None
            } else {
                Some(read_limited(&path, HANDOFF_LIMIT)?)
            };
        }
        self.verify_resume()?;
        Ok(self.pending.is_some())
    }
    pub fn pending(&self) -> Option<(&str, &[u8])> {
        self.pending
            .as_ref()
            .map(|r| (r.id.as_str(), r.bytes.as_slice()))
    }
    pub fn verify_resume(&self) -> Result<()> {
        self.audit_resume(None)
    }
    fn audit_resume(&self, temp: Option<&Path>) -> Result<()> {
        self.verify()?;
        if self.dir_key.is_none() {
            return Ok(());
        }
        if self.record.is_none() && (self.handoff.is_some() || self.pending.is_some()) {
            return Err(Invalid);
        }
        for item in fs::read_dir(&self.dir).map_err(|_| Invalid)? {
            let path = item.map_err(|_| Invalid)?.path();
            if Some(path.as_path()) != temp
                && ![NAME, HANDOFF_NAME, PENDING]
                    .iter()
                    .any(|n| self.dir.join(n) == path)
            {
                return Err(Invalid);
            }
        }
        for (name, r) in [(HANDOFF_NAME, &self.handoff), (PENDING, &self.pending)] {
            let path = self.dir.join(name);
            match r {
                Some(expected) if read_limited(&path, HANDOFF_LIMIT)? == *expected => {}
                None if missing(&path)? => {}
                _ => return Err(Invalid),
            }
        }
        Ok(())
    }
    pub fn commit_resume(
        &mut self,
        bytes: Vec<u8>,
        switch: bool,
        check: impl Fn() -> bool,
    ) -> Result<()> {
        self.verify_resume()?;
        if self.handoff.is_none()
            || self.pending.is_some() != switch
            || bytes.is_empty()
            || bytes.len() > if switch { LIMIT } else { HANDOFF_LIMIT }
            || !check()
        {
            return Err(Invalid);
        }
        let dest = self.dir.join(if switch { NAME } else { PENDING });
        let tmp = self.dir.join(format!(".resume-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| PublishUnknown)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| PublishUnknown)?;
        let id = handle_key(&file).map_err(|_| PublishUnknown)?;
        if key(&tmp, false).as_ref() != Ok(&id) {
            return Err(PublishUnknown);
        }
        let written = check()
            && file.write_all(&bytes).is_ok()
            && check()
            && file.sync_all().is_ok()
            && check();
        drop(file);
        let pending = Record { id, bytes };
        if !written
            || self.audit_resume(Some(&tmp)).is_err()
            || read(&tmp).as_ref() != Ok(&pending)
            || !check()
        {
            // Never unlink a replacement or a second link, even on cancellation.
            if self.audit_resume(Some(&tmp)).is_ok()
                && inspect_private_single_link_key(&tmp).as_ref() == Ok(&pending.id)
                && fs::remove_file(&tmp).is_ok()
                && self.verify_resume().is_ok()
            {
                return Err(Invalid);
            }
            return Err(PublishUnknown);
        }
        if switch {
            fs::rename(&tmp, &dest).map_err(|_| PublishUnknown)?;
            self.record = Some(pending);
        } else {
            fs::hard_link(&tmp, &dest).map_err(|_| PublishUnknown)?;
            if key(&tmp, false).as_ref() != Ok(&pending.id)
                || key(&dest, false).as_ref() != Ok(&pending.id)
                || !check()
            {
                return Err(PublishUnknown);
            }
            fs::remove_file(tmp).map_err(|_| PublishUnknown)?;
            self.pending = Some(pending);
        }
        self.verify_resume().map_err(|_| PublishUnknown)
    }
    /// Keep the original handoff. Caller owns both existing locks.
    pub fn discard_unpromoted(&mut self, check: impl FnOnce() -> bool) -> Result<()> {
        self.verify_resume()?;
        if self.handoff.is_none() || self.pending.is_none() || !check() {
            return Err(Invalid);
        }
        fs::remove_file(self.dir.join(PENDING)).map_err(|_| PublishUnknown)?;
        self.pending = None;
        self.verify_resume().map_err(|_| PublishUnknown)
    }

    pub fn finish_resume_step(&mut self, check: impl FnOnce() -> bool) -> Result<()> {
        self.verify_resume()?;
        if self.pending.is_none() || !check() {
            return Err(Invalid);
        }
        let (name, slot) = if self.handoff.is_some() {
            (HANDOFF_NAME, &mut self.handoff)
        } else {
            (PENDING, &mut self.pending)
        };
        fs::remove_file(self.dir.join(name)).map_err(|_| PublishUnknown)?;
        *slot = None;
        self.verify_resume().map_err(|_| PublishUnknown)
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        self.record.as_ref().map(|r| r.bytes.as_slice())
    }
    pub fn profile_key(&self) -> Option<&str> {
        self.record.as_ref().map(|r| r.id.as_str())
    }
    pub fn profile_sha256(&self) -> Option<String> {
        self.record.as_ref().map(|r| sha256_lower_hex(&r.bytes))
    }
    pub fn handoff_bytes(&self) -> Option<&[u8]> {
        self.handoff.as_ref().map(|r| r.bytes.as_slice())
    }
    pub fn handoff_key(&self) -> Option<&str> {
        self.handoff.as_ref().map(|r| r.id.as_str())
    }
    pub fn identities(&self) -> Option<(&str, &str)> {
        Some((&self.base_key, self.dir_key.as_deref()?))
    }

    /// Strict directory audit for `daily park` (pre-handoff) and `daily parked`.
    /// Requires existing `F` and `target-v1.json`, rejects any unknown/temp entries in `F`,
    /// and reports whether `parked-v1.json` is absent or present.
    pub fn inspect_strict_dir_entries(&self) -> Result<HandoffPresence> {
        self.verify()?;
        if self.dir_key.is_none() || self.record.is_none() {
            return Err(Invalid);
        }
        let mut saw_profile = false;
        let mut saw_handoff = false;
        for entry in fs::read_dir(&self.dir).map_err(|_| Invalid)? {
            let entry = entry.map_err(|_| Invalid)?;
            let name = entry.file_name();
            if name == NAME {
                saw_profile = true;
            } else if name == HANDOFF_NAME {
                saw_handoff = true;
            } else {
                return Err(Invalid);
            }
        }
        if !saw_profile {
            return Err(Invalid);
        }
        Ok(if saw_handoff {
            HandoffPresence::Present
        } else {
            HandoffPresence::Absent
        })
    }

    /// Reads and binds `parked-v1.json` (<= 4 KiB, single-link, exact private mode/ACL)
    /// into this store handle when present, after strictly auditing `F`.
    pub fn load_handoff(&mut self) -> Result<HandoffPresence> {
        match self.inspect_strict_dir_entries()? {
            HandoffPresence::Absent => {
                self.handoff = None;
                Ok(HandoffPresence::Absent)
            }
            HandoffPresence::Present => {
                let path = self.dir.join(HANDOFF_NAME);
                let rec = read_limited(&path, HANDOFF_LIMIT)?;
                self.handoff = Some(rec);
                self.verify_with_handoff()?;
                Ok(HandoffPresence::Present)
            }
        }
    }

    /// Verifies `U`, `F`, `target-v1.json`, strict `F` entries, and `parked-v1.json` state.
    pub fn verify_with_handoff(&self) -> Result<()> {
        let presence = self.inspect_strict_dir_entries()?;
        let path = self.dir.join(HANDOFF_NAME);
        match (&self.handoff, presence) {
            (None, HandoffPresence::Absent) => Ok(()),
            (Some(rec), HandoffPresence::Present)
                if read_limited(&path, HANDOFF_LIMIT)? == *rec =>
            {
                Ok(())
            }
            _ => Err(Invalid),
        }
    }

    fn verify_base(&self) -> Result<()> {
        let (u, id) = inspect_base(&self.raw)?;
        if u != self.u || id != self.base_key {
            return Err(Invalid);
        }
        Ok(())
    }
    fn verify_dirs(&self) -> Result<()> {
        self.verify_base()?;
        match &self.dir_key {
            None if missing(&self.dir)? => Ok(()),
            Some(id) if directory(&self.dir)? == *id => Ok(()),
            _ => Err(Invalid),
        }
    }
    pub fn verify(&self) -> Result<()> {
        self.verify_dirs()?;
        let path = self.dir.join(NAME);
        match &self.record {
            None if self.dir_key.is_none() || missing(&path)? => Ok(()),
            Some(record) if read(&path)? == *record => Ok(()),
            _ => Err(Invalid),
        }
    }
    /// Paths come from the same canonical, pinned observation. Only the two
    /// publication names must share a filesystem.
    pub fn separated(&self, targets: [(&Path, &str); 3]) -> Result<()> {
        self.separated_with(targets, |path| key(path, true))
    }

    fn separated_with(
        &self,
        targets: [(&Path, &str); 3],
        identity: impl Fn(&Path) -> Result<String>,
    ) -> Result<()> {
        let [(data, data_id), (runtime, runtime_id), (root, _)] = targets;
        // Existing F may have a different preserved case on case-insensitive
        // volumes. Compare its canonical spelling to the canonical target paths.
        let dir = if self.dir_key.is_some() {
            fs::canonicalize(&self.dir).map_err(|_| Invalid)?
        } else {
            self.dir.clone()
        };
        for (a, b) in [(data, runtime), (&dir, data), (&dir, runtime), (&dir, root)] {
            if a.starts_with(b) || b.starts_with(a) {
                return Err(Invalid);
            }
        }

        // Include U itself: a missing F would be below any target that
        // aliases U or one of its ancestors. U may also contain siblings.
        for path in self.u.ancestors() {
            let id = identity(path)?;
            if (path == self.u && id != self.base_key)
                || targets.iter().any(|(_, target)| *target == id)
            {
                return Err(Invalid);
            }
        }
        if let Some(profile) = &self.dir_key {
            if identity(&dir)? != *profile {
                return Err(Invalid);
            }
        } else if !missing(&dir)? {
            return Err(Invalid);
        }
        // Compare each pinned leaf to the opposite chain, never two entire
        // chains: sharing an ordinary ancestor (or a volume) is legitimate.
        for (target, pin) in targets {
            for path in target.ancestors() {
                let id = identity(path)?;
                if (path == target && id != pin)
                    || self.dir_key.as_ref() == Some(&id)
                    || (target == data && id == runtime_id)
                    || (target == runtime && id == data_id)
                {
                    return Err(Invalid);
                }
            }
        }
        Ok(())
    }

    pub fn prepare(&mut self, deadline: Instant) -> Result<()> {
        if self.record.is_some() {
            return Err(Invalid);
        }
        self.verify_base()?;
        if self.dir_key.is_none() {
            if Instant::now() >= deadline {
                return Err(Timeout);
            }
            #[cfg(windows)]
            let created = win_acl::create_exclusive(&self.dir).map_err(|_| Invalid)?;
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                match fs::DirBuilder::new().mode(0o700).create(&self.dir) {
                    Ok(()) => true,
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
                    _ => return Err(Invalid),
                }
            };
            self.verify_base()?;
            if !created {
                return Err(Conflict);
            }
            self.dir_key = Some(directory(&self.dir)?);
        }
        self.verify_dirs()?;
        if !missing(&self.dir.join(NAME))? {
            return Err(Conflict);
        }
        Ok(())
    }

    /// Synchronous through confirmation. No detached writer can publish on timeout.
    pub fn publish(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        check: impl FnMut(&Self) -> bool,
    ) -> Result<()> {
        self.publish_inner(bytes, deadline, check, Instant::now)
    }
    fn publish_inner(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        mut check: impl FnMut(&Self) -> bool,
        now: impl Fn() -> Instant,
    ) -> Result<()> {
        if self.record.is_some()
            || self.dir_key.is_none()
            || bytes.is_empty()
            || bytes.len() > LIMIT
        {
            return Err(Invalid);
        }
        self.verify_dirs()?;
        let dest = self.dir.join(NAME);
        let tmp = self.dir.join(format!(".daily-{}.tmp", Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| Invalid)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| Invalid)?;
        let id = handle_key(&file)?;
        if key(&tmp, false)? != id {
            return Err(Invalid);
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Invalid)?;
        drop(file);
        let pending = Record { id, bytes };
        let result = (|| {
            if !check(self) {
                return Err(Invalid);
            }
            self.verify_dirs()?;
            if read(&tmp)? != pending {
                return Err(Invalid);
            }
            if !missing(&dest)? {
                return Err(Conflict);
            }
            if now() >= deadline {
                return Err(Timeout);
            }
            match fs::hard_link(&tmp, &dest) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Conflict),
                Err(_) => Err(PublishUnknown),
            }
        })();
        if let Err(e) = result {
            if e != PublishUnknown
                && self.verify_dirs().is_ok()
                && read(&tmp).is_ok_and(|r| r == pending)
            {
                let _ = fs::remove_file(&tmp);
            }
            return Err(e);
        }
        // A second name may now exist. From here on all uncertainty dominates
        // timeouts, loss of the target and conflicts. Never roll back dest.
        if self.verify_dirs().is_err()
            || key(&tmp, false).as_ref() != Ok(&pending.id)
            || key(&dest, false).as_ref() != Ok(&pending.id)
            || fs::remove_file(&tmp).is_err()
        {
            return Err(PublishUnknown);
        }
        self.record = Some(pending);
        if !check(self) || self.verify().is_err() || now() >= deadline {
            return Err(PublishUnknown);
        }
        Ok(())
    }

    /// Publishes `parked-v1.json` into existing `F` without overwriting, reusing E.3a's
    /// same-directory temporary object, sync, pre-link identity/deadline check, hard-link
    /// commit, unlink, single-link readback, and ambiguity handling.
    pub fn publish_handoff(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        check: impl FnMut(&Self) -> bool,
    ) -> Result<()> {
        self.publish_handoff_inner(bytes, deadline, check, Instant::now)
    }

    fn verify_handoff_dir_with_temp(&self, tmp_name: &std::ffi::OsStr) -> Result<()> {
        self.verify()?;
        let mut saw_profile = false;
        let mut saw_tmp = false;
        for entry in fs::read_dir(&self.dir).map_err(|_| Invalid)? {
            let entry = entry.map_err(|_| Invalid)?;
            let name = entry.file_name();
            if name == NAME {
                saw_profile = true;
            } else if name == tmp_name {
                saw_tmp = true;
            } else if name == HANDOFF_NAME {
                return Err(Conflict);
            } else {
                return Err(Invalid);
            }
        }
        if !saw_profile || !saw_tmp {
            return Err(Invalid);
        }
        Ok(())
    }

    fn publish_handoff_inner(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        mut check: impl FnMut(&Self) -> bool,
        now: impl Fn() -> Instant,
    ) -> Result<()> {
        if self.record.is_none()
            || self.dir_key.is_none()
            || self.handoff.is_some()
            || bytes.is_empty()
            || bytes.len() > HANDOFF_LIMIT
        {
            return Err(Invalid);
        }
        if self.inspect_strict_dir_entries()? == HandoffPresence::Present {
            return Err(Conflict);
        }
        let dest = self.dir.join(HANDOFF_NAME);
        let tmp_name_str = format!(".parked-{}.tmp", Uuid::new_v4());
        let tmp = self.dir.join(&tmp_name_str);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(windows)]
        win_acl::private_temp_file_options(&mut opts);
        let mut file = opts.open(&tmp).map_err(|_| Invalid)?;
        #[cfg(windows)]
        win_acl::apply_user_only_file_dacl(&file, &tmp).map_err(|_| Invalid)?;
        verify_open_object(&tmp, &file, false, true).map_err(|_| Invalid)?;
        let id = handle_key(&file)?;
        if key(&tmp, false)? != id {
            return Err(Invalid);
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Invalid)?;
        drop(file);
        let pending = Record { id, bytes };
        let tmp_os = std::ffi::OsStr::new(&tmp_name_str);
        let result = (|| {
            if !check(self) {
                return Err(Invalid);
            }
            self.verify_handoff_dir_with_temp(tmp_os)?;
            if read_limited(&tmp, HANDOFF_LIMIT)? != pending {
                return Err(Invalid);
            }
            if !missing(&dest)? {
                return Err(Conflict);
            }
            if now() >= deadline {
                return Err(Timeout);
            }
            match fs::hard_link(&tmp, &dest) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Conflict),
                Err(_) => Err(PublishUnknown),
            }
        })();
        if let Err(e) = result {
            if e != PublishUnknown
                && self.verify_dirs().is_ok()
                && read_limited(&tmp, HANDOFF_LIMIT).is_ok_and(|r| r == pending)
            {
                let _ = fs::remove_file(&tmp);
            }
            return Err(e);
        }
        // Once hard_link succeeds, a second name may exist. Never roll back dest;
        // any uncertainty dominates expiry, drift, and conflicts.
        if self.verify().is_err()
            || key(&tmp, false).as_ref() != Ok(&pending.id)
            || key(&dest, false).as_ref() != Ok(&pending.id)
            || fs::remove_file(&tmp).is_err()
        {
            return Err(PublishUnknown);
        }
        self.handoff = Some(pending);
        if !check(self) || self.verify_with_handoff().is_err() || now() >= deadline {
            return Err(PublishUnknown);
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
#[path = "../../tests/support/daily_base.rs"]
mod daily_base;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            #[cfg(windows)]
            let root = PathBuf::from(env::var_os("USERPROFILE").unwrap());
            #[cfg(unix)]
            let root = env::temp_dir().canonicalize().unwrap();
            let dir = root.join(format!("mnem-daily-test-{}", Uuid::new_v4()));
            ensure_private_dir(&dir).unwrap();
            let f = Self(dir);
            f.create_base();
            f
        }
        fn create_base(&self) {
            #[cfg(windows)]
            daily_base::create_user_base(&self.u());
            #[cfg(unix)]
            ensure_private_dir(&self.u()).unwrap();
        }
        fn u(&self) -> PathBuf {
            self.0.join("U")
        }
        fn open(&self) -> Store {
            Store::at(self.u()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn end() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn trusted_absent_existing_and_indeterminate_never_adopt_a_racing_directory() {
        let f = Fixture::new();
        let mut loser = f.open();
        assert!(loser.identities().is_none());
        let mut winner = f.open();
        winner.prepare(end()).unwrap();
        assert_eq!(loser.prepare(end()), Err(Conflict));
        assert!(loser.identities().is_none());
        assert_eq!(winner.identities(), f.open().identities());
        assert!(fs::read_dir(&winner.dir).unwrap().next().is_none());
        fs::rename(&winner.dir, f.0.join("old")).unwrap();
        ensure_private_dir(&winner.dir).unwrap();
        assert_eq!(winner.verify(), Err(Invalid));
        fs::write(winner.dir.join(".git"), b"gitdir: elsewhere").unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::rename(&winner.dir, f.0.join("in-git")).unwrap();
        fs::write(&winner.dir, b"not a directory").unwrap();
        assert!(Store::at(f.u()).is_err());
        assert_eq!(fs::read(&winner.dir).unwrap(), b"not a directory");
    }

    #[test]
    fn replaced_base_before_load_or_before_creation_is_never_used() {
        let f = Fixture::new();
        let mut s = f.open();
        fs::rename(f.u(), f.0.join("old")).unwrap();
        assert!(Store::at(f.u()).is_err());
        f.create_base();
        assert_eq!(s.verify(), Err(Invalid));
        assert_eq!(s.prepare(end()), Err(Invalid));
        assert!(!s.dir.exists());
        fs::write(f.0.join(".git"), b"").unwrap();
        assert!(Store::at(f.u()).is_err());
    }

    #[test]
    fn sync_then_expiry_or_drift_never_dispatches_even_after_return() {
        for expired in [true, false] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let deadline = end();
            let mut calls = 0;
            let result = s.publish_inner(
                b"pending".to_vec(),
                deadline,
                |_| {
                    calls += 1;
                    expired
                },
                || deadline,
            );
            assert_eq!(result, Err(if expired { Timeout } else { Invalid }));
            assert_eq!(calls, 1);
            assert!(!s.dir.join(NAME).exists());
            std::thread::sleep(Duration::from_millis(20));
            assert!(fs::read_dir(&s.dir).unwrap().next().is_none());
        }
    }

    #[test]
    fn competing_profile_and_truncated_temporary_file_are_not_overwritten() {
        let f = Fixture::new();
        let mut a = f.open();
        a.prepare(end()).unwrap();
        let mut b = f.open();
        let dest = a.dir.join(NAME);
        let partial = a.dir.join(".daily-interrupted.tmp");
        write_private_file_atomic(&partial, b"{").unwrap();
        assert!(f.open().bytes().is_none());
        a.publish(b"winner".to_vec(), end(), |_| true).unwrap();
        assert_eq!(b.publish(b"loser".to_vec(), end(), |_| true), Err(Conflict));
        assert_eq!(fs::read(&dest).unwrap(), b"winner");
        assert_eq!(fs::read(partial).unwrap(), b"{");
        write_private_file_atomic(&dest, b"winner").unwrap();
        assert_eq!(a.verify(), Err(Invalid));
    }

    #[test]
    fn unconfirmed_commit_dominates_expiry_or_target_drift() {
        for drift in [false, true] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let deadline = end();
            let committed = Cell::new(false);
            let checked = Cell::new(false);
            let result = s.publish_inner(
                b"published".to_vec(),
                deadline,
                |_| {
                    if committed.replace(true) {
                        return !drift;
                    }
                    true
                },
                || {
                    if checked.replace(true) {
                        deadline
                    } else {
                        Instant::now()
                    }
                },
            );
            assert_eq!(result, Err(PublishUnknown));
            assert_eq!(f.open().bytes(), Some(b"published".as_slice()));
        }
    }

    #[test]
    fn unsafe_directory_or_changed_temporary_object_never_publishes() {
        let f = Fixture::new();
        let mut s = f.open();
        s.prepare(end()).unwrap();
        let dir = s.dir.clone();
        let result = s.publish(b"not committed".to_vec(), end(), |_| {
            let tmp = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
            fs::write(tmp, b"{").unwrap();
            true
        });
        assert_eq!(result, Err(Invalid));
        assert!(!dir.join(NAME).exists());
        loosen_permissions_for_testing(&dir, true).unwrap();
        assert!(Store::at(f.u()).is_err());
        assert!(verify_private_dir(&dir).is_err());
    }

    #[test]
    fn replacement_after_sync_cannot_redirect_publication() {
        for replace_base in [false, true] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            let path = if replace_base { f.u() } else { s.dir.clone() };
            let res = s.publish(b"private".to_vec(), end(), |_| {
                fs::rename(&path, f.0.join("saved")).unwrap();
                if replace_base {
                    f.create_base();
                } else {
                    ensure_private_dir(&path).unwrap();
                }
                true
            });
            assert_eq!(res, Err(Invalid));
            assert!(!s.dir.join(NAME).exists());
            assert!(!f.0.join("saved").join(NAME).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_read_only_directory_fail_closed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let f = Fixture::new();
        let dir = f.open().dir;
        symlink(f.0.join("missing"), &dir).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::remove_file(&dir).unwrap();
        ensure_private_dir(&dir).unwrap();
        symlink(f.0.join("missing"), dir.join(NAME)).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::remove_file(dir.join(NAME)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(Store::at(f.u()).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(f.u(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Store::at(f.u()).is_err());
    }

    #[test]
    fn lexical_nesting_rejected_before_object_lookup() {
        let f = Fixture::new();
        let s = f.open();
        let d = f.0.join("D");
        let r = f.0.join("R");
        let root = f.0.join("root");
        let check = |data: &Path, runtime: &Path, workspace: &Path| {
            s.separated_with([(data, "d"), (runtime, "r"), (workspace, "w")], |_| {
                panic!("lexical overlap must reject before lookup")
            })
        };
        for p in [&s.dir, &s.u, &s.dir.join("child")] {
            assert!(check(p, &r, &root).is_err());
            assert!(check(&d, p, &root).is_err());
            assert!(check(&d, &r, p).is_err());
        }
        assert!(check(&d, &d.join("r"), &root).is_err());
        assert!(check(&r.join("d"), &r, &root).is_err());
    }

    #[test]
    fn aliases_in_either_direction_fail_before_and_after_creation() {
        let f = Fixture::new();
        let mut s = f.open();
        let ancestor = s.u.parent().unwrap().to_owned();
        let dirs = ["D", "R", "Root"].map(|name| ancestor.join(name).join("leaf"));
        // The same file index on two distinct synthetic volumes is legal.
        let targets = [
            (dirs[0].as_path(), "a:1"),
            (dirs[1].as_path(), "a:2"),
            (dirs[2].as_path(), "b:1"),
        ];
        let resolve = |p: &Path| -> Result<String> {
            for (path, id) in targets {
                if path == p {
                    return Ok(id.into());
                }
                if path.parent() == Some(p) {
                    return Ok(format!("parent-{id}"));
                }
            }
            key(p, true)
        };
        // Inject one alias, drift or failed lookup without changing any path.
        let reject =
            |store: &Store, pins: [(&Path, &str); 3], alias: &Path, value: Option<&str>| {
                let result = store.separated_with(pins, |p| {
                    if p == alias {
                        value.map(str::to_owned).ok_or(Invalid)
                    } else {
                        resolve(p)
                    }
                });
                assert_eq!(result, Err(Invalid));
            };
        s.separated_with(targets, resolve).unwrap();
        for (i, (_, id)) in targets.iter().enumerate() {
            reject(&s, targets, &ancestor, Some(id));
            let mut same_base = targets;
            same_base[i].1 = &s.base_key;
            reject(&s, same_base, targets[i].0, Some(&s.base_key));
        }
        assert!(!s.dir.exists());
        s.prepare(end()).unwrap();
        s.separated_with(targets, resolve).unwrap();
        let profile = s.dir_key.as_deref().unwrap();
        for (i, (target, id)) in targets.iter().copied().enumerate() {
            let mut same = targets;
            same[i].1 = profile;
            reject(&s, same, target, Some(profile));
            reject(&s, targets, target.parent().unwrap(), Some(profile));
            reject(&s, targets, &ancestor, Some(id));
            reject(&s, targets, target.parent().unwrap(), None);
            reject(&s, targets, target, Some("changed"));
        }
        reject(&s, targets, dirs[0].parent().unwrap(), Some(targets[1].1));
        reject(&s, targets, dirs[1].parent().unwrap(), Some(targets[0].1));
    }

    #[test]
    fn resume_rotation_rechecks_after_sync_and_preserves_old_object() {
        let f = Fixture::new();
        let paths =
            crate::resolve_and_prepare_paths(Some(&f.0.join("data")), Some(&f.0.join("runtime")))
                .unwrap();
        write_private_file_atomic(&paths.secret_file, b"synthetic").unwrap();
        let key = inspect_private_single_link_key(&paths.secret_file).unwrap();
        let calls = std::cell::Cell::new(0);
        let result = rotate_resume_admin(&paths, &key, || {
            calls.set(calls.get() + 1);
            calls.get() == 1
        });
        assert!(result.is_err());
        assert_eq!(calls.get(), 2);
        assert_eq!(
            inspect_private_single_link_key(&paths.secret_file).unwrap(),
            key
        );
        assert_eq!(fs::read(&paths.secret_file).unwrap(), b"synthetic");
    }
    #[test]
    fn delivery_intent_excludes_other_mutations_and_binds_exact_parent() {
        let f = Fixture::new();
        let mut store = f.open();
        store.prepare(end()).unwrap();
        store.publish(b"before".to_vec(), end(), |_| true).unwrap();
        assert!(
            store
                .update_delivery_profile(b"after".to_vec(), || true)
                .is_err()
        );
        store
            .save_change(false, false, b"conversion".to_vec(), || true)
            .unwrap();
        assert!(store.commit_reissue_pending(vec![1], || true).is_err());
        assert!(store.inspect_strict_dir_entries().is_err());
        let mut stale = f.open();
        stale.load_daily_state().unwrap();
        store
            .save_change(false, true, b"prepared".to_vec(), || true)
            .unwrap();
        assert!(stale.clear_change(false, || true).is_err());
        assert!(
            store
                .update_delivery_profile(b"after".to_vec(), || false)
                .is_err()
        );
        assert_eq!(store.bytes(), Some(b"before".as_slice()));
        store
            .update_delivery_profile(b"after".to_vec(), || true)
            .unwrap();
        assert_eq!(store.delivery_pending().unwrap().1, b"prepared");
        store.clear_change(false, || true).unwrap();
        assert_eq!(f.open().bytes(), Some(b"after".as_slice()));
        assert_eq!(
            store.inspect_strict_dir_entries(),
            Ok(HandoffPresence::Absent)
        );
    }
    #[test]
    fn sealed_resume_attempt_rejects_the_unselected_copy() {
        let f = Fixture::new();
        let mut store = f.open();
        store.prepare(end()).unwrap();
        store.publish(b"A".to_vec(), end(), |_| true).unwrap();
        store
            .publish_handoff(b"H".to_vec(), end(), |_| true)
            .unwrap();
        assert!(store.select_resume_members(b"S".to_vec(), || true).is_err());
        store.commit_resume(b"P".to_vec(), false, || true).unwrap();
        let mut stale = f.open();
        stale.load_daily_state().unwrap();
        assert!(
            store
                .select_resume_members(b"S".to_vec(), || false)
                .is_err()
        );
        assert_eq!(store.pending().unwrap().1, b"P");
        store.select_resume_members(b"S".to_vec(), || true).unwrap();
        assert!(stale.commit_resume(b"B".to_vec(), true, || true).is_err());
        assert!(stale.discard_unpromoted(|| true).is_err());
        assert!(
            store
                .save_change(true, false, b"C".to_vec(), || true)
                .is_err()
        );
        assert_eq!(store.pending().unwrap().1, b"S");
        store.discard_unpromoted(|| true).unwrap();
        assert_eq!(store.bytes(), Some(b"A".as_slice()));
        assert_eq!(store.handoff_bytes(), Some(b"H".as_slice()));
    }
    #[test]
    fn reconcile_cancel_only_removes_its_own_temp() {
        // Entry, create, write, sync, final pre-replace check.
        for (stop, tamper) in [(2, 0), (3, 0), (4, 0), (5, 0), (5, 1), (5, 2)] {
            let f = Fixture::new();
            let mut s = f.open();
            s.prepare(end()).unwrap();
            s.publish(b"A".to_vec(), end(), |_| true).unwrap();
            s.publish_handoff(b"H".to_vec(), end(), |_| true).unwrap();
            s.commit_resume(b"P".to_vec(), false, || true).unwrap();
            let dir = s.dir.clone();
            let calls = std::cell::Cell::new(0);
            let result = s.commit_resume(b"B".to_vec(), true, || {
                calls.set(calls.get() + 1);
                if calls.get() != stop {
                    return true;
                }
                if tamper != 0 {
                    let tmp = fs::read_dir(&dir)
                        .unwrap()
                        .flatten()
                        .find(|e| e.path().extension().is_some_and(|x| x == "tmp"))
                        .unwrap()
                        .path();
                    if tamper == 1 {
                        fs::hard_link(tmp, dir.join("extra")).unwrap();
                    } else {
                        fs::rename(&tmp, dir.join("extra")).unwrap();
                        fs::write(tmp, b"replacement").unwrap();
                    }
                }
                false
            });
            assert_eq!(calls.get(), stop);
            if tamper != 0 {
                assert_eq!(result, Err(PublishUnknown));
                assert!(s.verify_resume().is_err());
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 5);
            } else {
                assert_eq!(result, Err(Invalid));
                s.verify_resume().unwrap();
            }
        }
    }
    #[test]
    fn reconcile_republication_stops_each_remaining_commit() {
        use crate::endpoint::{PublicationPin, publish_endpoint_atomic};
        use mnemosyne_protocol::{
            CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH,
            DEFAULT_MCP_PATH, ENDPOINT_SCHEMA_VERSION, EndpointMetadata,
        };
        for done in 0..=2 {
            let f = Fixture::new();
            let paths = crate::resolve_and_prepare_paths(
                Some(&f.0.join("data")),
                Some(&f.0.join("runtime")),
            )
            .unwrap();
            let ep = EndpointMetadata {
                schema_version: ENDPOINT_SCHEMA_VERSION,
                control_protocol_version: CONTROL_PROTOCOL_VERSION.into(),
                instance_id: Uuid::new_v4(),
                data_dir_id: paths.data_dir_id.clone(),
                pid: std::process::id(),
                http_addr: "127.0.0.1:43111".parse().unwrap(),
                mcp_path: DEFAULT_MCP_PATH.into(),
                control_path: DEFAULT_CONTROL_PATH.into(),
                started_at_unix_ms: 1,
                credential_backend: CredentialBackendKind::ProtectedSecretFile,
                credential_generation: 1,
                credential_revoked: false,
            };
            let publish = || publish_endpoint_atomic(&paths, &ep).unwrap().unwrap();
            let _first = publish();
            let pin = PublicationPin::capture(&paths, &ep).unwrap();
            let valid = || pin.matches(&paths, &ep);
            let mut s = f.open();
            s.prepare(end()).unwrap();
            s.publish(b"A".to_vec(), end(), |_| true).unwrap();
            s.publish_handoff(b"H".to_vec(), end(), |_| true).unwrap();
            s.commit_resume(b"P".to_vec(), false, || true).unwrap();
            let mut original = f.open();
            assert!(original.load_resume().unwrap());
            if done > 0 {
                s.commit_resume(b"B".to_vec(), true, valid).unwrap();
            }
            if done > 1 {
                s.finish_resume_step(valid).unwrap();
            }
            let _new = publish();
            assert!(crate::endpoint::publication_is_live(&paths, &ep));
            let result = if done == 0 {
                s.commit_resume(b"B".to_vec(), true, valid)
            } else {
                s.finish_resume_step(valid)
            };
            assert_eq!(result, Err(Invalid));
            s.verify_resume().unwrap();
            assert_eq!(original.verify_resume().is_ok(), done == 0);
            assert!(s.pending().is_some());
            assert_eq!(s.handoff_bytes().is_some(), done < 2);
        }
    }
    #[test]
    fn reconcile_retires_snapshot_already_read_by_child() {
        let f = Fixture::new();
        let mut s = f.open();
        s.prepare(end()).unwrap();
        s.publish(b"A".to_vec(), end(), |_| true).unwrap();
        s.publish_handoff(b"H".to_vec(), end(), |_| true).unwrap();
        s.commit_resume(b"P".to_vec(), false, || true).unwrap();
        let mut child = f.open();
        assert!(child.load_resume().unwrap());
        s.discard_unpromoted(|| true).unwrap();
        assert!(child.verify_resume().is_err());
        s.commit_resume(b"next".to_vec(), false, || true).unwrap();
        assert!(child.verify_resume().is_err());
        s.verify_resume().unwrap();
    }
    #[test]
    fn resume_publication_preserves_each_unconfirmed_boundary() {
        let f = Fixture::new();
        let mut s = f.open();
        s.prepare(end()).unwrap();
        s.publish(b"A".to_vec(), end(), |_| true).unwrap();
        s.publish_handoff(b"H".to_vec(), end(), |_| true).unwrap();
        for switch in [false, true] {
            let bytes = if switch { b"B" } else { b"P" };
            assert!(s.commit_resume(bytes.to_vec(), switch, || false).is_err());
            assert_eq!(s.bytes(), Some(b"A".as_slice()));
            s.commit_resume(bytes.to_vec(), switch, || true).unwrap();
            let mut seen = f.open();
            assert!(seen.load_resume().unwrap());
            assert_eq!(seen.pending(), s.pending());
            assert_eq!(seen.handoff_bytes(), Some(b"H".as_slice()));
            assert_eq!(seen.bytes(), s.bytes());
        }
        for remaining in [true, false] {
            assert!(s.finish_resume_step(|| false).is_err());
            s.verify_resume().unwrap();
            s.finish_resume_step(|| true).unwrap();
            let mut seen = f.open();
            assert_eq!(seen.load_resume().unwrap(), remaining);
            assert!(seen.handoff_bytes().is_none());
            assert_eq!(seen.bytes(), Some(b"B".as_slice()));
        }
    }
    #[test]
    fn handoff_publish_handles_expiry_competition_ambiguity_and_single_link() {
        // 1. Sync then expiry -> Timeout, no parked-v1.json, temp cleaned up.
        let f = Fixture::new();
        let mut s = f.open();
        s.prepare(end()).unwrap();
        s.publish(b"profile-v1".to_vec(), end(), |_| true).unwrap();
        assert_eq!(
            s.inspect_strict_dir_entries().unwrap(),
            HandoffPresence::Absent
        );
        let deadline = end();
        let res = s.publish_handoff_inner(b"handoff-1".to_vec(), deadline, |_| true, || deadline);
        assert_eq!(res, Err(Timeout));
        assert!(!s.dir.join(HANDOFF_NAME).exists());
        assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 1);

        // 2. Drift in pre-link check -> Invalid, no parked-v1.json, temp cleaned up.
        let res = s.publish_handoff(b"handoff-2".to_vec(), end(), |_| false);
        assert_eq!(res, Err(Invalid));
        assert!(!s.dir.join(HANDOFF_NAME).exists());
        assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 1);

        // 3. Competing parked-v1.json -> Conflict, original winner preserved.
        let mut s2 = f.open();
        s.publish_handoff(b"winner-handoff".to_vec(), end(), |_| true)
            .unwrap();
        assert_eq!(
            s2.publish_handoff(b"loser-handoff".to_vec(), end(), |_| true),
            Err(Conflict)
        );
        assert_eq!(
            fs::read(s.dir.join(HANDOFF_NAME)).unwrap(),
            b"winner-handoff"
        );

        // 4. Extra hard link on parked-v1.json fails strict load_handoff.
        let extra = f.0.join("extra-link");
        fs::hard_link(s.dir.join(HANDOFF_NAME), &extra).unwrap();
        let mut s3 = f.open();
        assert_eq!(s3.load_handoff(), Err(Invalid));
        fs::remove_file(&extra).unwrap();
        assert_eq!(s3.load_handoff().unwrap(), HandoffPresence::Present);
        assert_eq!(s3.handoff_bytes(), Some(b"winner-handoff".as_slice()));

        // 5. Unexpected temp file in F fails inspect_strict_dir_entries.
        let stray = s.dir.join(".parked-stray.tmp");
        write_private_file_atomic(&stray, b"{").unwrap();
        assert_eq!(s3.inspect_strict_dir_entries(), Err(Invalid));
        fs::remove_file(&stray).unwrap();
        assert_eq!(
            s3.inspect_strict_dir_entries().unwrap(),
            HandoffPresence::Present
        );

        // 6. Post-link expiry or drift -> PublishUnknown, never deletes parked-v1.json.
        for drift in [false, true] {
            let f2 = Fixture::new();
            let mut st = f2.open();
            st.prepare(end()).unwrap();
            st.publish(b"profile-v1".to_vec(), end(), |_| true).unwrap();
            let dl = end();
            let committed = Cell::new(false);
            let checked = Cell::new(false);
            let res = st.publish_handoff_inner(
                b"published-handoff".to_vec(),
                dl,
                |_| {
                    if committed.replace(true) {
                        return !drift;
                    }
                    true
                },
                || {
                    if checked.replace(true) {
                        dl
                    } else {
                        Instant::now()
                    }
                },
            );
            assert_eq!(res, Err(PublishUnknown));
            let mut reader = f2.open();
            assert_eq!(reader.load_handoff().unwrap(), HandoffPresence::Present);
            assert_eq!(
                reader.handoff_bytes(),
                Some(b"published-handoff".as_slice())
            );
        }
    }

    #[test]
    fn inspect_private_single_link_key_verifies_metadata_without_read_data_access() {
        let f = Fixture::new();
        let secret_dir = f.0.join("secret-dir");
        ensure_private_dir(&secret_dir).unwrap();
        let secret = secret_dir.join("auth.token");
        write_private_file_atomic(&secret, b"top-secret-token").unwrap();

        let expected = key(&secret, false).unwrap();
        assert_eq!(inspect_private_single_link_key(&secret).unwrap(), expected);

        #[cfg(windows)]
        {
            use std::io::Read as _;
            let mut meta_only = open_metadata_only_no_follow(&secret).unwrap();
            let mut buf = [0u8; 4];
            assert!(
                meta_only.read(&mut buf).is_err(),
                "metadata-only handle must not have FILE_READ_DATA access"
            );
        }

        // Extra hard link and loosened ACL/permissions must be rejected.
        let extra = secret_dir.join("auth.link");
        fs::hard_link(&secret, &extra).unwrap();
        assert_eq!(inspect_private_single_link_key(&secret), Err(Invalid));
        fs::remove_file(&extra).unwrap();

        loosen_permissions_for_testing(&secret, false).unwrap();
        assert_eq!(inspect_private_single_link_key(&secret), Err(Invalid));
    }
}
